//! Que los paquetes elegidos se puedan instalar juntos — **comprobado antes de
//! formatear**.
//!
//! # Por qué existe
//!
//! Una instalación real murió así: alguien eligió Firefox, Firefox arrastra
//! `ffmpeg`, `ffmpeg` pide el `jack` virtual —que tiene dos proveedores— y
//! pacman eligió `jack2`, que conflictúa con el `pipewire-jack` que el
//! escritorio exige. `pacstrap` salió con «unresolvable package conflicts
//! detected» **después** de haber formateado el disco.
//!
//! Eso último es lo que hace que valga un módulo entero. El error en sí se
//! arregla nombrando el proveedor como objetivo —`paquetes.txt` ya lo hace con
//! los tres que conocemos— pero esa lista se mantiene a mano, y el próximo
//! complemento que sume una dependencia virtual nueva vuelve a romper igual: sin
//! aviso, y con el disco ya en blanco.
//!
//! Esto no elige proveedores ni arregla la lista. Lo único que hace es
//! **preguntar antes**, cuando el disco todavía está intacto y el peor
//! desenlace posible es un mensaje.
//!
//! # Por qué no alcanza `pacman -Sp`
//!
//! Porque no detecta conflictos. Comprobado sobre una raíz vacía con la lista
//! que rompió la instalación: imprime `jack2` **y** `pipewire-jack` en la misma
//! salida y termina con código 0. La detección de conflictos vive en la
//! preparación de la transacción, que `-p` se saltea.
//!
//! Así que la resolución se le pide a pacman —eso lo hace bien— y la
//! comparación la hacemos acá, con lo que la propia base de datos declara: dos
//! paquetes no pueden convivir si uno choca con el nombre del otro, o con un
//! nombre virtual que el otro ocupa. Es la misma regla que aplica pacman.

use std::collections::BTreeSet;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

/// Lo que la base de datos dice de un paquete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ficha {
    pub nombre: String,
    /// Los nombres que ocupa además del suyo, incluidos los virtuales.
    pub provee: BTreeSet<String>,
    /// Con qué declara no poder convivir.
    pub conflictos: BTreeSet<String>,
}

/// Dos paquetes que no pueden instalarse juntos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choque {
    pub uno: String,
    pub otro: String,
    /// El nombre por el que chocan: el de un paquete, o el virtual que ocupa.
    /// Es el dato que dice qué proveedor hay que fijar.
    pub por: String,
}

impl std::fmt::Display for Choque {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} y {} no pueden convivir (por «{}»)",
            self.uno, self.otro, self.por
        )
    }
}

/// Le saca la restricción de versión a una entrada de dependencia.
///
/// `foo>=1.2` es `foo` para comparar nombres. Los `libfoo.so=0-64` quedan con su
/// nombre de biblioteca, que es lo que hay que comparar de ellos.
fn nombre_solo(entrada: &str) -> &str {
    match entrada.find(['<', '>', '=']) {
        Some(i) => &entrada[..i],
        None => entrada,
    }
}

/// Si la entrada lleva restricción de versión.
///
/// **Las versionadas se ignoran**, y es a propósito. Un `conflicts=('foo<1.2')`
/// suele estar satisfecho en una instalación nueva, donde todo viene al día, así
/// que tratarlo como un choque frenaría instalaciones legítimas. Este módulo
/// puede pasar por alto un conflicto; lo que no puede es inventar uno, porque de
/// eso depende que se pueda instalar.
fn versionada(entrada: &str) -> bool {
    entrada.contains(['<', '>', '='])
}

/// Lee la salida de `LC_ALL=C pacman -Si`.
///
/// El `LC_ALL=C` no es decorativo: los nombres de los campos están traducidos, y
/// en un sistema en español esto tendría que buscar «En conflicto con». Se fija
/// el idioma al invocar y acá se leen los nombres en inglés, que son estables.
///
/// Los valores largos siguen en las líneas de abajo, indentados — pacman corta
/// las listas al ancho de la terminal— así que una continuación se pega al campo
/// que venía.
pub fn leer_fichas(salida: &str) -> Vec<Ficha> {
    let mut fichas = Vec::new();
    let mut nombre = String::new();
    let mut provee = BTreeSet::new();
    let mut conflictos = BTreeSet::new();
    // Cuál de los tres campos que nos interesan viene continuando.
    let mut campo = "";

    let cerrar = |nombre: &mut String,
                  provee: &mut BTreeSet<String>,
                  conflictos: &mut BTreeSet<String>,
                  fichas: &mut Vec<Ficha>| {
        if !nombre.is_empty() {
            fichas.push(Ficha {
                nombre: std::mem::take(nombre),
                provee: std::mem::take(provee),
                conflictos: std::mem::take(conflictos),
            });
        }
    };

    for linea in salida.lines() {
        if linea.trim().is_empty() {
            cerrar(&mut nombre, &mut provee, &mut conflictos, &mut fichas);
            campo = "";
            continue;
        }

        let continuacion = linea.starts_with(char::is_whitespace);
        if continuacion {
            if !campo.is_empty() {
                let destino = if campo == "provee" {
                    &mut provee
                } else {
                    &mut conflictos
                };
                sumar(destino, linea);
            }
            continue;
        }

        let Some((clave, valor)) = linea.split_once(':') else {
            campo = "";
            continue;
        };
        let valor = valor.trim();

        match clave.trim() {
            "Name" => {
                // Un nuevo `Name` sin línea vacía en el medio cierra el anterior:
                // `pacman -Si` de un paquete que está en dos repositorios lo
                // imprime dos veces seguidas.
                cerrar(&mut nombre, &mut provee, &mut conflictos, &mut fichas);
                nombre = valor.to_string();
                campo = "";
            }
            "Provides" => {
                campo = "provee";
                sumar(&mut provee, valor);
            }
            "Conflicts With" => {
                campo = "conflictos";
                sumar(&mut conflictos, valor);
            }
            // Cualquier otro campo corta la continuación: si no, la lista de
            // `Depends On` se sumaría al campo anterior.
            _ => campo = "",
        }
    }
    cerrar(&mut nombre, &mut provee, &mut conflictos, &mut fichas);

    fichas
}

/// Suma las entradas de una línea al conjunto, salteando `None` y las vacías.
fn sumar(destino: &mut BTreeSet<String>, texto: &str) {
    for entrada in texto.split_whitespace() {
        if entrada != "None" {
            destino.insert(entrada.to_string());
        }
    }
}

/// Busca pares que no puedan convivir en un conjunto ya resuelto.
///
/// La regla es la de pacman: un paquete choca con otro si lo nombra en sus
/// conflictos, o si nombra un virtual que el otro ocupa. Se mira en las dos
/// direcciones porque sólo uno de los dos suele declararlo —`pipewire-jack`
/// nombra a `jack2`, y `jack2` no lo nombra a él— y **cada par se informa una
/// vez**, que con datos reales importa más de lo que parece: `pacman -Si` sobre
/// 689 paquetes devolvió 1246 fichas, porque las que están en dos repositorios
/// vienen dos veces. Sin deduplicar, un solo problema se informaba dos veces y
/// la comparación hacía cuatro veces el trabajo.
///
/// De un nombre repetido se conserva la primera ficha. Es la que pacman
/// instalaría: elige por orden de repositorio, y ése es el orden en que las
/// imprimió.
pub fn choques(fichas: &[Ficha]) -> Vec<Choque> {
    // Índice de nombre ocupado → quién lo ocupa, incluido el nombre propio.
    // Con esto cada conflicto se resuelve por búsqueda en lugar de recorrer
    // todas las fichas contra todas.
    let mut unicas: Vec<&Ficha> = Vec::with_capacity(fichas.len());
    let mut vistas: BTreeSet<&str> = BTreeSet::new();
    for ficha in fichas {
        if vistas.insert(ficha.nombre.as_str()) {
            unicas.push(ficha);
        }
    }

    let mut duenos: std::collections::BTreeMap<&str, Vec<&str>> = std::collections::BTreeMap::new();
    for ficha in &unicas {
        duenos
            .entry(ficha.nombre.as_str())
            .or_default()
            .push(ficha.nombre.as_str());
        for provisto in &ficha.provee {
            duenos
                .entry(nombre_solo(provisto))
                .or_default()
                .push(ficha.nombre.as_str());
        }
    }

    let mut encontrados = Vec::new();
    // Los pares ya informados, con los dos nombres en orden, para que «a choca
    // con b» y «b choca con a» sean el mismo hallazgo.
    let mut informados: BTreeSet<(&str, &str)> = BTreeSet::new();

    for ficha in &unicas {
        for conflicto in &ficha.conflictos {
            // Las versionadas no cuentan: ver [`versionada`].
            if versionada(conflicto) {
                continue;
            }
            let nombre = nombre_solo(conflicto);
            let Some(candidatos) = duenos.get(nombre) else {
                continue;
            };

            for otro in candidatos {
                // Un paquete que choca con un virtual que él mismo ocupa —como
                // `jack2` con `jack`— no choca consigo mismo.
                if *otro == ficha.nombre.as_str() {
                    continue;
                }
                let par = if ficha.nombre.as_str() < *otro {
                    (ficha.nombre.as_str(), *otro)
                } else {
                    (*otro, ficha.nombre.as_str())
                };
                if informados.insert(par) {
                    encontrados.push(Choque {
                        uno: par.0.to_string(),
                        otro: par.1.to_string(),
                        por: nombre.to_string(),
                    });
                }
            }
        }
    }

    encontrados
}

/// Cada cuánto se le pregunta al hijo si terminó.
const SONDEO: Duration = Duration::from_millis(100);

/// Cómo se supervisa cada llamada a pacman.
///
/// Sin esto la comprobación era una espera ciega: `pacman -Syp` descarga las
/// bases de todos los repositorios, y con un espejo lento o una conexión que se
/// corta no hay tope. Peor, el botón de cancelar no alcanzaba a este proceso
/// —sólo señala al grupo publicado— así que apretarlo no interrumpía nada
/// durante toda esa ventana, que es justo cuando el disco todavía está intacto y
/// cancelar tendría que ser gratis.
pub struct Vigilancia<'v> {
    /// Tope de tiempo para cada llamada a pacman.
    pub plazo: Duration,
    /// Si se pidió cancelar la instalación.
    pub cancelado: &'v AtomicBool,
    /// Dónde publicar el grupo de procesos del hijo, para que quien atiende la
    /// cancelación pueda alcanzarlo. Se deja en cero al terminar: un grupo que
    /// ya no existe podría ser el de otro proceso que reutilizó el número.
    pub grupo: &'v AtomicI32,
}

/// Corre pacman con tope de tiempo, dejándose cancelar, y devuelve si le fue bien.
///
/// **La salida va a archivos y no a tuberías.** `pacman -Si` sobre los 689
/// paquetes de una instalación imprime 880 KB, muchísimo más de lo que aguanta
/// el buffer de una tubería, y un bucle que sólo pregunta si el hijo terminó
/// —sin vaciar esa tubería— deja a los dos procesos esperándose para siempre.
/// Con archivos el bucle puede sondear tranquilo, y de paso los dos quedan
/// dentro de la raíz de prueba, que se borra al final.
fn correr(
    mut comando: Command,
    salida_a: &Path,
    error_a: &Path,
    vigilancia: &Vigilancia,
) -> Result<bool, String> {
    // Si ya se pidió cancelar, no se lanza nada: el resultado es la cancelación,
    // no un error de que falta pacman. En un entorno sin pacman —el runner del
    // CI, o un Debian/Fedora de desarrollo— el spawn fallaría y taparía el
    // motivo real, y la cancelación es lo que de verdad pasó.
    if vigilancia.cancelado.load(Ordering::SeqCst) {
        return Err("la instalación se canceló".to_string());
    }
    let archivo_salida = std::fs::File::create(salida_a)
        .map_err(|e| format!("no se pudo escribir la salida: {e}"))?;
    let archivo_error =
        std::fs::File::create(error_a).map_err(|e| format!("no se pudo escribir el error: {e}"))?;

    comando
        .stdin(Stdio::null())
        .stdout(archivo_salida)
        .stderr(archivo_error)
        // Su propio grupo, igual que archinstall: pacman puede tener hijos
        // bajando archivos, y matando sólo al padre seguirían tirando de la red.
        .process_group(0);

    let mut hijo = comando
        .spawn()
        .map_err(|e| format!("no se pudo ejecutar pacman: {e}"))?;
    let grupo = hijo.id() as i32;
    vigilancia.grupo.store(grupo, Ordering::SeqCst);

    let empezo = Instant::now();
    let resultado = loop {
        if vigilancia.cancelado.load(Ordering::SeqCst) {
            matar(grupo);
            break Err("la instalación se canceló".to_string());
        }
        match hijo.try_wait() {
            Ok(Some(estado)) => break Ok(estado.success()),
            Ok(None) => {}
            Err(e) => break Err(format!("no se pudo esperar a pacman: {e}")),
        }
        if empezo.elapsed() >= vigilancia.plazo {
            matar(grupo);
            break Err(format!(
                "pacman no contestó en {} s",
                vigilancia.plazo.as_secs()
            ));
        }
        std::thread::sleep(SONDEO);
    };

    vigilancia.grupo.store(0, Ordering::SeqCst);
    // Recoge al hijo después de matarlo, para no dejar un zombi.
    let _ = hijo.wait();
    resultado
}

/// Mata al grupo entero.
fn matar(grupo: i32) {
    // SEGURIDAD: `kill` recibe dos enteros y no toca memoria. El PID negativo es
    // la forma documentada de señalar a un grupo entero.
    unsafe {
        libc::kill(-grupo, libc::SIGKILL);
    }
}

/// Resuelve la lista contra una raíz vacía y devuelve los pares incompatibles.
///
/// `dir` es donde se arma esa raíz: tiene que ser escribible y se deja limpia
/// antes de usarla, para que no quede el resultado de una corrida anterior.
///
/// **Un fallo de este chequeo no es un fallo de la instalación.** Devuelve `Err`
/// cuando no pudo comprobar —no hay base de datos sincronizada, pacman no está,
/// se cayó la red— y quien lo llama tiene que seguir adelante avisando. Al revés
/// sería peor que el problema que resuelve: un chequeo roto dejaría el
/// instalador sin poder instalar nada.
pub fn revisar(
    paquetes: &[String],
    dir: &Path,
    vigilancia: &Vigilancia,
) -> Result<Vec<Choque>, String> {
    if paquetes.is_empty() {
        return Ok(Vec::new());
    }

    let raiz = dir.join("resolucion");
    let db = raiz.join("var/lib/pacman");
    let _ = std::fs::remove_dir_all(&raiz);
    std::fs::create_dir_all(&db).map_err(|e| format!("no se pudo crear {}: {e}", db.display()))?;

    let veredicto = veredicto(paquetes, &raiz, &db, vigilancia);

    // La raíz de prueba se borra pase lo que pase, y no sólo al entrar. Las
    // bases de los repositorios que `resolver` sincroniza adentro son decenas de
    // MiB, y `dir` es `/run/vasak-installer`: en el medio vivo eso es tmpfs, o
    // sea RAM, que quedaría ocupada durante toda la instalación para nada.
    let _ = std::fs::remove_dir_all(&raiz);

    veredicto
}

/// ¿Responde algún espejo? — **comprobado antes de formatear.**
///
/// Lo primero que hace `pacstrap` es `pacman -Syy`: sincronizar las bases de los
/// repositorios. Con el espejo caído muere ahí —pero para entonces el disco ya
/// está formateado, y el error queda enterrado en el registro de archinstall—.
/// Esto corre el mismo `pacman -Sy` antes, con el disco todavía intacto.
///
/// A diferencia de [`revisar`], **un fallo acá sí frena la instalación**: sin un
/// espejo que responda no hay nada que instalar, así que seguir sólo garantiza un
/// disco en blanco. Sólo comprueba que las bases se bajen; que después cada
/// paquete esté y pueda convivir lo miran la resolución y [`revisar`].
///
/// shortcut: vuelve a sincronizar lo que [`revisar`] sincroniza enseguida
/// después; en el camino feliz son unos segundos sobre tmpfs, y en el que
/// importa —sin espejo— esto corta antes de que `revisar` llegue a correr. Si la
/// doble sincronización llega a molestar, unificar las dos en una sola base.
pub fn espejos_alcanzables(dir: &Path, vigilancia: &Vigilancia) -> Result<(), String> {
    sincronizar(dir, None, vigilancia)
}

/// El trabajo de [`espejos_alcanzables`], con una costura para las pruebas.
///
/// `config` deja apuntar a un `pacman.conf` propio —un espejo muerto, en las
/// pruebas— en vez del del sistema. En producción es `None`.
fn sincronizar(dir: &Path, config: Option<&Path>, vigilancia: &Vigilancia) -> Result<(), String> {
    let raiz = dir.join("espejos");
    let db = raiz.join("var/lib/pacman");
    let _ = std::fs::remove_dir_all(&raiz);
    std::fs::create_dir_all(&db).map_err(|e| format!("no se pudo crear {}: {e}", db.display()))?;

    let error = raiz.join("sync.err");
    let mut comando = Command::new("pacman");
    comando
        .arg("-Sy")
        .arg("--dbpath")
        .arg(&db)
        .arg("--noconfirm");
    if let Some(config) = config {
        comando.arg("--config").arg(config);
    }
    let resultado = correr(comando, &raiz.join("sync.out"), &error, vigilancia);

    // El error se lee antes de borrar la raíz: `pacman` escribe ahí el motivo
    // real —el TLS EOF del espejo, por ejemplo—, que es lo que hay que mostrar.
    // El cierre sólo se evalúa en `Ok(false)`: ver [`interpretar_sync`].
    let veredicto = interpretar_sync(resultado, || {
        std::fs::read_to_string(&error)
            .unwrap_or_default()
            .trim()
            .to_string()
    });

    // Las bases bajadas son decenas de MiB en tmpfs: se borran pase lo que pase,
    // igual que en [`revisar`].
    let _ = std::fs::remove_dir_all(&raiz);
    veredicto
}

/// Traduce el resultado de [`correr`] a un veredicto de sincronización.
///
/// `leer_error` da el stderr de `pacman`, y **sólo se lo llama en `Ok(false)`**
/// —pacman corrió y salió con error—: leer el archivo en los otros casos sería
/// trabajo al pepe. Es la parte con lógica, separada para poder probar los tres
/// caminos sin pacman ni privilegios.
fn interpretar_sync(
    resultado: Result<bool, String>,
    leer_error: impl FnOnce() -> String,
) -> Result<(), String> {
    match resultado {
        Ok(true) => Ok(()),
        Ok(false) => Err(leer_error()),
        Err(motivo) => Err(motivo),
    }
}

/// El trabajo de [`revisar`], sin la limpieza.
///
/// Separado para que la raíz de prueba se borre por los dos caminos sin repetir
/// el borrado en cada `return`.
fn veredicto(
    paquetes: &[String],
    raiz: &Path,
    db: &Path,
    vigilancia: &Vigilancia,
) -> Result<Vec<Choque>, String> {
    let nombres = resolver(paquetes, raiz, db, vigilancia)?;
    if nombres.is_empty() {
        return Err("pacman no devolvió ningún paquete".into());
    }

    let fichas = describir(&nombres, raiz, db, vigilancia)?;

    // **Sin fichas de todos, no hay veredicto.** `describir` ignora el estado de
    // salida a propósito —`pacman -Si` falla si *algún* nombre no está y aun así
    // describe los demás— así que un fallo total devuelve una salida vacía. Sin
    // esto, `choques` no encontraría nada, `revisar` diría `Ok(vec![])` y quien
    // llama registraría «sin conflictos» y formatearía el disco sin que la
    // comprobación se haya hecho. Es justo el desenlace que este módulo existe
    // para evitar, y por eso se exige la lista completa: los nombres salieron de
    // la resolución de pacman, así que están todos en los repositorios y todos
    // tienen que poder describirse.
    let faltan = faltantes(&nombres, &fichas);
    if !faltan.is_empty() {
        return Err(format!(
            "pacman describió {} de {} paquetes; falta {}",
            nombres.len() - faltan.len(),
            nombres.len(),
            muestra(&faltan)
        ));
    }

    Ok(choques(&fichas))
}

/// Los nombres pedidos que la base no describió.
///
/// Es la comprobación que separa «no hay conflictos» de «no se pudo comprobar».
/// Los nombres salen de la resolución de pacman, así que están todos en los
/// repositorios: uno que no se pueda describir significa que la consulta falló,
/// no que el paquete sea raro.
fn faltantes<'n>(nombres: &'n [String], fichas: &[Ficha]) -> Vec<&'n str> {
    let descritos: BTreeSet<&str> = fichas.iter().map(|f| f.nombre.as_str()).collect();
    nombres
        .iter()
        .map(String::as_str)
        .filter(|n| !descritos.contains(n))
        .collect()
}

/// Unos pocos nombres para el mensaje, no los seiscientos.
///
/// Cuando la consulta falla entera faltan *todos*, y un error con 689 nombres
/// adentro no se lee: tapa la parte que explica qué pasó.
fn muestra(nombres: &[&str]) -> String {
    const TOPE: usize = 5;
    if nombres.len() <= TOPE {
        return nombres.join(", ");
    }
    format!(
        "{} y {} más",
        nombres[..TOPE].join(", "),
        nombres.len() - TOPE
    )
}

/// Los nombres de todo lo que se instalaría, dependencias incluidas.
///
/// Se sincroniza primero para resolver con la misma base que va a usar
/// `pacstrap`: la del medio vivo es de cuando se armó la imagen, y una lista
/// vieja daría un veredicto viejo. Si sincronizar no se puede —sin red, sin
/// privilegios— se cae a copiar la base que haya, que es mejor que no comprobar.
fn resolver(
    paquetes: &[String],
    raiz: &Path,
    db: &Path,
    vigilancia: &Vigilancia,
) -> Result<Vec<String>, String> {
    let lista = raiz.join("resueltos.txt");
    let error = raiz.join("resueltos.err");

    let imprimir = |sincronizar: bool| -> Result<bool, String> {
        let mut comando = Command::new("pacman");
        comando.arg(if sincronizar { "-Syp" } else { "-Sp" });
        comando
            .args(["--print-format", "%n"])
            .arg("--root")
            .arg(raiz)
            .arg("--dbpath")
            .arg(db)
            .arg("--noconfirm")
            .args(paquetes);
        correr(comando, &lista, &error, vigilancia)
    };

    let exitoso = match imprimir(true) {
        Ok(true) => true,
        // Una cancelación no se reintenta: se pidió parar, no otra vía.
        Err(motivo) if vigilancia.cancelado.load(Ordering::SeqCst) => return Err(motivo),
        _ => {
            copiar_base(db)?;
            imprimir(false)?
        }
    };

    if !exitoso {
        // El error de pacman importa tal cual: si la lista ya es irresoluble por
        // otro motivo —un paquete que no existe— eso es lo que hay que decir.
        let texto = std::fs::read_to_string(&error).unwrap_or_default();
        return Err(texto.trim().to_string());
    }

    Ok(std::fs::read_to_string(&lista)
        .map_err(|e| format!("no se pudo leer la lista resuelta: {e}"))?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Copia la base sincronizada del sistema vivo a la raíz de prueba.
fn copiar_base(db: &Path) -> Result<(), String> {
    let origen = Path::new("/var/lib/pacman/sync");
    let destino = db.join("sync");
    std::fs::create_dir_all(&destino).map_err(|e| e.to_string())?;

    let entradas = std::fs::read_dir(origen).map_err(|e| {
        format!(
            "no hay base de datos sincronizada en {}: {e}",
            origen.display()
        )
    })?;
    let mut copiados = 0;
    for entrada in entradas.flatten() {
        if entrada.path().is_file() {
            std::fs::copy(entrada.path(), destino.join(entrada.file_name()))
                .map_err(|e| e.to_string())?;
            copiados += 1;
        }
    }

    if copiados == 0 {
        return Err("la base de datos de pacman está vacía".into());
    }
    Ok(())
}

/// Le pregunta a la base qué ocupa y con qué choca cada paquete.
fn describir(
    nombres: &[String],
    raiz: &Path,
    db: &Path,
    vigilancia: &Vigilancia,
) -> Result<Vec<Ficha>, String> {
    let descripcion = raiz.join("descripcion.txt");
    let error = raiz.join("descripcion.err");

    let mut comando = Command::new("pacman");
    comando
        .arg("-Si")
        .arg("--dbpath")
        .arg(db)
        .args(nombres)
        // El idioma se fija acá: los nombres de los campos están traducidos, y
        // el analizador lee los de inglés.
        .env("LC_ALL", "C");

    // El estado de salida no se mira a propósito: `pacman -Si` sale con error si
    // **algún** nombre no está en los repositorios, y aun así imprime todos los
    // demás. Lo que decide si la consulta sirvió es que estén descritos todos los
    // nombres, y eso lo comprueba `veredicto` con `faltantes`.
    correr(comando, &descripcion, &error, vigilancia)?;

    let texto = std::fs::read_to_string(&descripcion)
        .map_err(|e| format!("no se pudo leer la descripción: {e}"))?;
    Ok(leer_fichas(&texto))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Una vigilancia para los tests: plazo corto, sin cancelación pedida.
    ///
    /// Devuelve también los dos átomos, porque `Vigilancia` los presta y tienen
    /// que vivir tanto como ella.
    fn vigilancia() -> (Box<AtomicBool>, Box<AtomicI32>) {
        (
            Box::new(AtomicBool::new(false)),
            Box::new(AtomicI32::new(0)),
        )
    }

    fn ficha(nombre: &str, provee: &[&str], conflictos: &[&str]) -> Ficha {
        Ficha {
            nombre: nombre.into(),
            provee: provee.iter().map(|s| s.to_string()).collect(),
            conflictos: conflictos.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// La salida real de `LC_ALL=C pacman -Si jack2 pipewire-jack`, recortada a
    /// los campos que este módulo lee más uno que tiene que ignorar.
    const SALIDA: &str = "\
Repository      : extra
Name            : jack2
Version         : 1.9.22-2
Depends On      : libsamplerate  libdb  celt
Provides        : jack  libjack.so=0-64
Conflicts With  : jack
Replaces        : None

Repository      : extra
Name            : pipewire-jack
Version         : 1:1.6.8-1
Depends On      : pipewire
Provides        : jack  libjack.so=0-64
Conflicts With  : jack  jack2  pipewire-jack-client
Replaces        : None
";

    #[test]
    fn se_leen_los_dos_paquetes_con_lo_que_ocupan_y_con_lo_que_chocan() {
        let fichas = leer_fichas(SALIDA);

        assert_eq!(fichas.len(), 2);
        assert_eq!(fichas[0].nombre, "jack2");
        assert!(fichas[0].provee.contains("jack"));
        assert!(fichas[0].conflictos.contains("jack"));
        assert!(fichas[1].conflictos.contains("jack2"));
    }

    #[test]
    fn el_valor_none_no_es_un_nombre() {
        let fichas = leer_fichas(SALIDA);
        assert!(fichas.iter().all(|f| !f.conflictos.contains("None")));
    }

    #[test]
    fn los_campos_que_no_interesan_no_se_cuelan() {
        // `Depends On` viene justo antes de `Provides`, y una continuación mal
        // atribuida metería `celt` entre lo que el paquete ocupa.
        let fichas = leer_fichas(SALIDA);
        assert!(fichas[0].provee.iter().all(|p| p != "celt"));
        assert!(fichas[0].conflictos.iter().all(|c| c != "libsamplerate"));
    }

    #[test]
    fn una_lista_cortada_en_varias_lineas_se_lee_entera() {
        // pacman corta las listas largas al ancho de la terminal y sigue en la
        // línea de abajo, indentada. Sin esto se perdería justamente el
        // proveedor que rompe.
        let texto = "\
Name            : pipewire-jack
Conflicts With  : jack  jack2
                  pipewire-jack-client
Replaces        : None
";
        let fichas = leer_fichas(texto);
        assert!(fichas[0].conflictos.contains("pipewire-jack-client"));
    }

    #[test]
    fn el_mismo_paquete_en_dos_repositorios_se_lee_dos_veces_y_no_choca() {
        // `pacman -Si jack2` con el paquete en `extra` y en un repo de CachyOS
        // lo imprime dos veces seguidas. Chocaría consigo mismo por `jack`.
        let texto = format!(
            "{}\n{}",
            SALIDA.split("\n\n").next().unwrap(),
            SALIDA.split("\n\n").next().unwrap()
        );
        let fichas = leer_fichas(&texto);

        assert_eq!(fichas.len(), 2, "las dos entradas se leen");
        assert!(choques(&fichas).is_empty(), "pero es el mismo paquete");
    }

    #[test]
    fn el_choque_de_la_instalacion_que_se_rompio() {
        // El caso real: `jack2` entró porque ffmpeg pide `jack` y pacman eligió
        // el default; `pipewire-jack` entró porque el escritorio lo exige.
        let choques = choques(&leer_fichas(SALIDA));

        assert_eq!(choques.len(), 1);
        assert_eq!(choques[0].uno, "jack2");
        assert_eq!(choques[0].otro, "pipewire-jack");
        // Por `jack`, el nombre **virtual**, y no por `jack2` —que también
        // serviría para detectarlo, porque `pipewire-jack` lo nombra—. Se llega
        // primero por el virtual, y es el dato útil de los dos: dice qué
        // dependencia con varios proveedores hay que fijar.
        assert_eq!(choques[0].por, "jack");
    }

    #[test]
    fn se_detecta_aunque_lo_declare_solo_uno_de_los_dos() {
        // `jack2` no nombra a `pipewire-jack`: sólo choca con el virtual `jack`.
        // Mirando en una sola dirección, la mitad de los pares se escapan.
        let a = ficha("jack2", &["jack"], &["jack"]);
        let b = ficha("pipewire-jack", &["jack"], &[]);

        assert_eq!(choques(&[a, b]).len(), 1);
    }

    #[test]
    fn un_conjunto_sin_conflictos_no_informa_nada() {
        let fichas = vec![
            ficha("pipewire-jack", &["jack"], &["jack", "jack2"]),
            ficha("ffmpeg", &[], &[]),
            ficha("firefox", &[], &[]),
        ];

        assert!(choques(&fichas).is_empty());
    }

    #[test]
    fn un_conflicto_con_version_no_frena_la_instalacion() {
        // Un `conflicts=('foo<1.2')` suele estar satisfecho en un sistema nuevo.
        // Tratarlo como choque frenaría instalaciones legítimas, y este módulo
        // puede pasar algo por alto pero no puede inventar nada.
        let a = ficha("nuevo", &[], &["viejo<1.2"]);
        let b = ficha("viejo", &[], &[]);

        assert!(choques(&[a, b]).is_empty());
    }

    #[test]
    fn un_conflicto_sin_version_con_el_nombre_pelado_si() {
        let a = ficha("nuevo", &[], &["viejo"]);
        let b = ficha("viejo", &[], &[]);

        assert_eq!(choques(&[a, b]).len(), 1);
    }

    #[test]
    fn un_solo_choque_aunque_el_paquete_este_en_dos_repositorios() {
        // Lo encontró la prueba con datos reales: `jack2` está en `extra` y en
        // un repo de CachyOS, así que `pacman -Si` lo devuelve dos veces y el
        // mismo problema se informaba dos veces. Un aviso repetido hace dudar de
        // si son dos problemas distintos.
        let fichas = vec![
            ficha("jack2", &["jack"], &["jack"]),
            ficha("jack2", &["jack"], &["jack"]),
            ficha("pipewire-jack", &["jack"], &["jack", "jack2"]),
        ];

        assert_eq!(choques(&fichas).len(), 1);
    }

    #[test]
    fn cada_par_se_informa_una_sola_vez() {
        // Los dos se nombran mutuamente; dos avisos del mismo problema hacen
        // dudar de si son dos problemas.
        let a = ficha("uno", &[], &["otro"]);
        let b = ficha("otro", &[], &["uno"]);

        assert_eq!(choques(&[a, b]).len(), 1);
    }

    #[test]
    fn un_paquete_que_la_base_no_describio_no_es_un_veredicto() {
        // El caso que importa: `describir` ignora el estado de salida a
        // propósito, así que una base ilegible devuelve vacío. Si eso pasara por
        // «no hay conflictos», el instalador formatearía el disco anunciando una
        // comprobación que no se hizo.
        let nombres = vec!["jack2".to_string(), "pipewire-jack".to_string()];

        assert_eq!(faltantes(&nombres, &[]), vec!["jack2", "pipewire-jack"]);
        assert_eq!(
            faltantes(&nombres, &leer_fichas(SALIDA)),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn tambien_se_nota_si_falta_uno_solo() {
        // Una descripción parcial tampoco alcanza: el que falta podría ser justo
        // el que choca.
        let nombres = vec!["jack2".to_string(), "otro".to_string()];

        assert_eq!(faltantes(&nombres, &leer_fichas(SALIDA)), vec!["otro"]);
    }

    #[test]
    fn el_mensaje_no_lista_seiscientos_nombres() {
        // Cuando la consulta falla entera faltan todos, y un error con 689
        // nombres adentro tapa la parte que explica qué pasó.
        let muchos: Vec<String> = (0..8).map(|i| format!("p{i}")).collect();
        let refs: Vec<&str> = muchos.iter().map(String::as_str).collect();

        assert_eq!(muestra(&refs), "p0, p1, p2, p3, p4 y 3 más");
        assert_eq!(muestra(&refs[..2]), "p0, p1");
    }

    #[test]
    fn la_raiz_de_prueba_no_queda_en_el_disco() {
        // `dir` es /run/vasak-installer, que en el medio vivo es tmpfs: las
        // bases de los repositorios que se sincronizan adentro serían decenas de
        // MiB de RAM ocupada durante toda la instalación.
        //
        // Se comprueba con un paquete que no existe, así que el camino que se
        // recorre es el de error — el que se olvidaba de limpiar.
        let dir = std::env::temp_dir().join(format!("vasak-conflictos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("crear el directorio de prueba");

        let (cancelado, grupo) = vigilancia();
        let v = Vigilancia {
            plazo: Duration::from_secs(30),
            cancelado: &cancelado,
            grupo: &grupo,
        };
        let _ = revisar(
            &["este-paquete-no-existe-en-ningun-repositorio".to_string()],
            &dir,
            &v,
        );

        assert!(!dir.join("resolucion").exists(), "quedó la raíz de prueba");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn una_cancelacion_corta_la_comprobacion_enseguida() {
        // El botón de cancelar está a la vista durante toda esta ventana, y
        // apretarlo no interrumpía nada: la comprobación seguía sincronizando
        // las bases hasta terminar. Es el peor momento para que un botón mienta,
        // porque todavía no se tocó el disco.
        let dir = std::env::temp_dir().join(format!("vasak-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("crear el directorio de prueba");

        let (cancelado, grupo) = vigilancia();
        cancelado.store(true, Ordering::SeqCst);
        let v = Vigilancia {
            plazo: Duration::from_secs(60),
            cancelado: &cancelado,
            grupo: &grupo,
        };

        let empezo = Instant::now();
        let resultado = revisar(&["vasakos-desktop".to_string()], &dir, &v);

        assert!(
            resultado.is_err(),
            "una cancelación no puede dar un veredicto"
        );
        // Sin esperar los 60 s del plazo ni lo que tarde la sincronización.
        assert!(
            empezo.elapsed() < Duration::from_secs(10),
            "tardó {:?}",
            empezo.elapsed()
        );
        // Y el grupo queda en cero: un número que ya no es de nadie podría ser
        // el de otro proceso que reutilizó el pid.
        assert_eq!(grupo.load(Ordering::SeqCst), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un `pacman.conf` con un único repositorio cuyo espejo rechaza la
    /// conexión al instante: el puerto 9 (descarte) de la propia máquina, sin
    /// red real. Así un espejo caído se reproduce igual en cualquier lado.
    fn config_con_espejo_muerto(dir: &Path) -> PathBuf {
        let config = dir.join("pacman.conf");
        let contenido = format!(
            "[options]\nArchitecture = auto\nDBPath = {}\n\n[core]\nServer = http://127.0.0.1:9/$repo\n",
            dir.join("dbpath-ignorado").display()
        );
        std::fs::write(&config, contenido).expect("escribir el pacman.conf de prueba");
        config
    }

    /// El cuerpo de la prueba del espejo caído; sólo corre como root, igual que
    /// el helper en producción (`pacman -Sy` se niega a sincronizar sin serlo).
    fn comprobar_espejo_muerto() {
        let dir = std::env::temp_dir().join(format!("vasak-espejo-muerto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("crear el directorio de prueba");
        let config = config_con_espejo_muerto(&dir);

        let (cancelado, grupo) = vigilancia();
        let v = Vigilancia {
            plazo: Duration::from_secs(30),
            cancelado: &cancelado,
            grupo: &grupo,
        };
        let resultado = sincronizar(&dir, Some(&config), &v);

        let motivo = resultado.expect_err("un espejo que no responde tiene que frenar");
        // Falla por el espejo y no por otra cosa (permisos, falta de root…): el
        // motivo es el stderr real de pacman, que es lo que se le muestra a quien
        // instala.
        assert!(
            motivo.contains("127.0.0.1"),
            "el motivo no nombra al espejo: {motivo}"
        );
        assert!(
            !motivo.contains("superusuario") && !motivo.contains("root"),
            "{motivo}"
        );
        // Sin fugas: las bases de prueba se borran también por el camino de error.
        assert!(!dir.join("espejos").exists(), "quedó la raíz de prueba");
        assert_eq!(grupo.load(Ordering::SeqCst), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn un_espejo_caido_frena_la_comprobacion_de_espejos() {
        // Es el bug: con el espejo caído `revisar` caía a la base vieja de la ISO
        // y pasaba, se formateaba el disco y recién ahí moría `pacstrap`.
        //
        // `pacman -Sy` exige ser root. Como root se corre directo; si no, la
        // prueba se relanza a sí misma en un espacio de nombres de usuario
        // (`unshare -r`), donde es root sin serlo en el sistema. Si el entorno
        // no lo permite, se avisa y no se prueba: nunca pasa en falso.
        //
        // Tampoco corre sin `pacman` (Debian, Fedora): `sincronizar` daría el
        // error de spawn y la aserción del espejo fallaría sin ser un bug.
        let hay_pacman = Command::new("pacman")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !hay_pacman {
            eprintln!("SIN PROBAR: `pacman` no está instalado en este equipo");
            return;
        }

        // SEGURIDAD: `geteuid` no recibe argumentos ni toca memoria.
        if unsafe { libc::geteuid() } == 0 {
            comprobar_espejo_muerto();
            return;
        }

        let hay_userns = Command::new("unshare")
            .args(["-r", "true"])
            .status()
            .map(|e| e.success())
            .unwrap_or(false);
        if !hay_userns {
            eprintln!("SIN PROBAR: ni root ni `unshare -r` disponibles para correr pacman -Sy");
            return;
        }

        let exe = std::env::current_exe().expect("ruta del ejecutable de prueba");
        let salida = Command::new("unshare")
            .args(["-r"])
            .arg(exe)
            .args([
                "--exact",
                "conflictos::tests::un_espejo_caido_frena_la_comprobacion_de_espejos",
            ])
            .output()
            .expect("relanzar la prueba como root");
        assert!(
            salida.status.success(),
            "falló como root:\n{}\n{}",
            String::from_utf8_lossy(&salida.stdout),
            String::from_utf8_lossy(&salida.stderr)
        );
    }

    #[test]
    fn cancelar_corta_la_comprobacion_de_espejos_enseguida() {
        // Igual que con `revisar`: es antes de tocar el disco, cancelar tiene que
        // ser gratis. No depende de root ni de la red: la cancelación se atiende
        // antes de mirar a pacman.
        let dir = std::env::temp_dir().join(format!("vasak-espejos-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("crear el directorio de prueba");
        let config = config_con_espejo_muerto(&dir);

        let (cancelado, grupo) = vigilancia();
        cancelado.store(true, Ordering::SeqCst);
        let v = Vigilancia {
            plazo: Duration::from_secs(60),
            cancelado: &cancelado,
            grupo: &grupo,
        };

        let empezo = Instant::now();
        let resultado = sincronizar(&dir, Some(&config), &v);

        assert_eq!(resultado, Err("la instalación se canceló".to_string()));
        assert!(
            empezo.elapsed() < Duration::from_secs(10),
            "tardó {:?}",
            empezo.elapsed()
        );
        assert_eq!(grupo.load(Ordering::SeqCst), 0);
        assert!(!dir.join("espejos").exists(), "quedó la raíz de prueba");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn espejos_alcanzables_cancelado_no_lanza_pacman_ni_deja_restos() {
        // Es la puerta pública: con la cancelación ya pedida corta sin spawnear
        // nada, así que anda también donde no hay pacman ni root.
        let dir = std::env::temp_dir().join(format!("vasak-espejos-pub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("crear el directorio de prueba");

        let (cancelado, grupo) = vigilancia();
        cancelado.store(true, Ordering::SeqCst);
        let v = Vigilancia {
            plazo: Duration::from_secs(60),
            cancelado: &cancelado,
            grupo: &grupo,
        };

        assert_eq!(
            espejos_alcanzables(&dir, &v),
            Err("la instalación se canceló".to_string())
        );
        assert_eq!(grupo.load(Ordering::SeqCst), 0);
        assert!(!dir.join("espejos").exists(), "quedó la raíz de prueba");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un directorio propio para cada prueba de `correr`.
    fn dir_de_prueba(nombre: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vasak-{nombre}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("crear el directorio de prueba");
        dir
    }

    #[test]
    fn correr_con_un_comando_que_falla_da_ok_false() {
        // `sh` existe en cualquier runner: ejercita el camino real de lanzar,
        // esperar y dejar el stderr en el archivo, sin pacman ni root.
        let dir = dir_de_prueba("correr-falla");
        let (cancelado, grupo) = vigilancia();
        let v = Vigilancia {
            plazo: Duration::from_secs(60),
            cancelado: &cancelado,
            grupo: &grupo,
        };
        let mut comando = Command::new("sh");
        comando.arg("-c").arg("echo 'TLS EOF' 1>&2; exit 1");
        let error = dir.join("sync.err");

        let resultado = correr(comando, &dir.join("sync.out"), &error, &v);

        assert_eq!(resultado, Ok(false));
        let texto = std::fs::read_to_string(&error).expect("leer el error");
        assert!(texto.contains("TLS EOF"), "el error fue {texto:?}");
        // Al terminar deja el grupo en cero: no apunta a un proceso ya muerto.
        assert_eq!(grupo.load(Ordering::SeqCst), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn correr_con_un_comando_que_anda_da_ok_true() {
        let dir = dir_de_prueba("correr-anda");
        let (cancelado, grupo) = vigilancia();
        let v = Vigilancia {
            plazo: Duration::from_secs(60),
            cancelado: &cancelado,
            grupo: &grupo,
        };
        let mut comando = Command::new("sh");
        comando.arg("-c").arg("exit 0");

        let resultado = correr(comando, &dir.join("sync.out"), &dir.join("sync.err"), &v);

        assert_eq!(resultado, Ok(true));
        assert_eq!(grupo.load(Ordering::SeqCst), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn la_sincronizacion_exitosa_no_lee_el_error() {
        let leido = std::cell::Cell::new(false);
        let r = interpretar_sync(Ok(true), || {
            leido.set(true);
            "no debería leerse".into()
        });
        assert_eq!(r, Ok(()));
        assert!(!leido.get(), "se leyó el error en un éxito");
    }

    #[test]
    fn la_sincronizacion_fallida_devuelve_el_stderr_de_pacman() {
        let leido = std::cell::Cell::new(0);
        let r = interpretar_sync(Ok(false), || {
            leido.set(leido.get() + 1);
            "TLS EOF".into()
        });
        assert_eq!(r, Err("TLS EOF".to_string()));
        assert_eq!(leido.get(), 1, "el cierre se llama una sola vez");
    }

    #[test]
    fn un_error_al_correr_pacman_pasa_tal_cual_sin_leer_el_error() {
        let leido = std::cell::Cell::new(false);
        let r = interpretar_sync(Err("x".to_string()), || {
            leido.set(true);
            "no debería leerse".into()
        });
        assert_eq!(r, Err("x".to_string()));
        assert!(!leido.get(), "se leyó el error en un Err");
    }

    #[test]
    fn sin_paquetes_no_hay_nada_que_comprobar() {
        // Y no se arma ninguna raíz de prueba: el directorio no existe, así que
        // si intentara crearla, esto fallaría.
        let inexistente = Path::new("/no/existe/este/directorio");
        let (cancelado, grupo) = vigilancia();
        let v = Vigilancia {
            plazo: Duration::from_secs(1),
            cancelado: &cancelado,
            grupo: &grupo,
        };

        assert_eq!(revisar(&[], inexistente, &v), Ok(Vec::new()));
    }

    #[test]
    fn el_choque_se_lee_como_una_frase() {
        let choque = Choque {
            uno: "jack2".into(),
            otro: "pipewire-jack".into(),
            por: "jack".into(),
        };

        assert_eq!(
            choque.to_string(),
            "jack2 y pipewire-jack no pueden convivir (por «jack»)"
        );
    }
}
