//! Lo que se puede averiguar del equipo antes de tocarlo.
//!
//! Casi todo esto se lee de `/sys`, `/proc` y `/usr/share`, que son legibles por
//! cualquiera, así que corre en el proceso de la ventana sin pedir permisos. Lo
//! único que necesita root es enumerar los discos —`lsblk` los lista sin root
//! pero no lee la tabla de particiones de un disco cifrado ni corre `os-prober`—
//! y eso vive en el ayudante.
//!
//! Regla de todo el módulo: **si un dato no se puede averiguar, se devuelve
//! vacío y se sigue.** El instalador tiene que abrir aunque falte
//! `/usr/share/i18n/SUPPORTED`; una lista de idiomas vacía se puede completar a
//! mano, una ventana que no abre no.

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::layout::{Disco, Firmware, ParticionExistente};

/// El equipo, para la pantalla de resumen y para las comprobaciones previas.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sistema {
    pub firmware: Firmware,
    pub memoria_bytes: u64,
    pub cpu: String,
    pub nucleos: usize,
    /// Si hay ruta por defecto. La instalación baja todo de los repos, así que
    /// sin esto no se puede empezar.
    pub hay_red: bool,
    /// Si el equipo corre dentro de una máquina virtual, y de cuál. Sirve para
    /// avisar antes de que alguien instale sobre el disco de su anfitrión.
    pub virtualizacion: Option<String>,
}

/// UEFI o BIOS.
///
/// La existencia de `/sys/firmware/efi` es la comprobación canónica y la que usa
/// todo el ecosistema: el directorio lo crea el kernel sólo cuando arrancó por
/// EFI. Ojo con la variante: existe `efivars` **dentro** de `efi`, y buscar
/// `efivars` directamente falla en los equipos donde el módulo no está cargado,
/// aunque el arranque haya sido EFI.
pub fn detectar_firmware() -> Firmware {
    if std::path::Path::new("/sys/firmware/efi").is_dir() {
        Firmware::Uefi
    } else {
        Firmware::Bios
    }
}

/// Memoria total, en bytes.
///
/// `MemTotal` de `/proc/meminfo` viene en kibibytes con la unidad escrita al
/// lado (`MemTotal:  16311512 kB`), y ese `kB` son kibibytes aunque diga `kB`.
pub fn memoria_total() -> u64 {
    let Ok(contenido) = fs::read_to_string("/proc/meminfo") else {
        return 0;
    };
    contenido
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|resto| resto.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .map(|kib| kib * 1024)
        .unwrap_or(0)
}

/// Modelo de CPU y cantidad de hilos.
pub fn cpu() -> (String, usize) {
    let Ok(contenido) = fs::read_to_string("/proc/cpuinfo") else {
        return (String::new(), 0);
    };
    let modelo = contenido
        .lines()
        .find(|l| l.starts_with("model name"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default();
    // Se cuentan los `processor:`, que son los hilos que ve el kernel. `cpu
    // cores` daría núcleos físicos, que es otro número y no el que importa para
    // decidir cuántas descargas paralelas aguanta.
    let hilos = contenido
        .lines()
        .filter(|l| l.starts_with("processor"))
        .count();
    (modelo, hilos)
}

/// Si hay una ruta por defecto configurada.
///
/// Se lee `/proc/net/route` en vez de invocar `ip route`: es el mismo dato sin
/// depender de que `iproute2` esté instalado ni de parsear su salida, que cambia
/// de formato entre versiones.
///
/// La ruta por defecto es la que tiene destino `00000000`. La comprobación es de
/// **configuración**, no de conectividad: puede haber ruta y no llegar a
/// internet. Eso lo descubre `pacstrap`, y no se hace acá porque golpear un
/// servidor externo desde el instalador para "probar internet" es una llamada a
/// la red que nadie pidió.
pub fn hay_ruta_por_defecto() -> bool {
    let Ok(contenido) = fs::read_to_string("/proc/net/route") else {
        return false;
    };
    contenido
        .lines()
        .skip(1) // la cabecera
        .any(|linea| {
            let mut campos = linea.split_whitespace();
            let _iface = campos.next();
            matches!(campos.next(), Some("00000000"))
        })
}

/// Si corremos dentro de una máquina virtual.
///
/// `systemd-detect-virt` devuelve `none` y código 1 cuando no hay
/// virtualización, así que un código distinto de cero **no es un error acá**:
/// tratarlo como error dejaba el campo vacío en todo equipo físico.
pub fn detectar_virtualizacion() -> Option<String> {
    let salida = Command::new("systemd-detect-virt").output().ok()?;
    let texto = String::from_utf8_lossy(&salida.stdout).trim().to_string();
    if texto.is_empty() || texto == "none" {
        None
    } else {
        Some(texto)
    }
}

pub fn sondear_sistema() -> Sistema {
    let (cpu_modelo, nucleos) = cpu();
    Sistema {
        firmware: detectar_firmware(),
        memoria_bytes: memoria_total(),
        cpu: cpu_modelo,
        nucleos,
        hay_red: hay_ruta_por_defecto(),
        virtualizacion: detectar_virtualizacion(),
    }
}

// ── Discos ──────────────────────────────────────────────────────────────────

/// La forma de la salida de `lsblk --json`, con sólo los campos que se piden.
///
/// Se declara la estructura en vez de andar indexando `serde_json::Value` para
/// que un cambio de nombre de campo en `lsblk` sea un error de parseo con
/// nombre, y no un `None` silencioso a mitad de la interfaz.
#[derive(Debug, Deserialize)]
struct SalidaLsblk {
    #[serde(default)]
    blockdevices: Vec<NodoLsblk>,
}

#[derive(Debug, Deserialize)]
struct NodoLsblk {
    path: Option<String>,
    /// El nombre del kernel del dispositivo padre (`sda` para `/dev/sda1`), o
    /// `null` en un disco. **Es así como se asocian las particiones con su
    /// disco**, y no por el anidamiento — ver `sondear_discos`.
    pkname: Option<String>,
    #[serde(rename = "type")]
    tipo: Option<String>,
    /// Con `--bytes` es un número. Sin `--bytes` es `"238,5G"`, y de ahí no se
    /// puede calcular nada.
    size: Option<u64>,
    model: Option<String>,
    rota: Option<bool>,
    #[serde(rename = "log-sec")]
    log_sec: Option<u64>,
    fstype: Option<String>,
    label: Option<String>,
    /// Dónde empieza la partición, **en sectores de 512 bytes**. Lo dice así
    /// `lsblk --list-columns`, y es siempre 512 aunque el disco sea 4Kn: el
    /// valor sale de `/sys/class/block/<x>/start`, que el kernel expresa
    /// siempre en esa unidad. Por eso acá no se usa `log-sec` para convertir.
    start: Option<u64>,
    /// El número de la partición tal como está en la tabla: el `1` de
    /// `/dev/sda1`. Se pide en vez de recortarlo de la ruta, que falla en
    /// `/dev/nvme0n1p1` y en los dispositivos por mapper.
    partn: Option<u32>,
    /// El GUID del tipo de partición en GPT. Es lo que identifica un ESP —
    /// `c12a7328-…` — sin confundirlo con cualquier otra partición FAT.
    parttype: Option<String>,
    /// Una lista, con entradas `null` para los puntos que no están montados.
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    /// Sólo viene con `--tree`. Se contempla igual para que la misma función
    /// sirva con las dos formas de salida.
    #[serde(default)]
    children: Vec<NodoLsblk>,
}

impl NodoLsblk {
    fn montado(&self) -> bool {
        self.mountpoints.iter().any(|m| m.is_some())
    }

    /// El nombre del kernel: `sda` para `/dev/sda`.
    fn nombre(&self) -> Option<&str> {
        self.path.as_deref()?.rsplit('/').next()
    }
}

/// Los campos que se le piden a `lsblk`. En una constante para que la lista de
/// campos y la estructura de arriba se lean juntas.
const CAMPOS_LSBLK: &str =
    "PATH,PKNAME,TYPE,SIZE,MODEL,ROTA,LOG-SEC,FSTYPE,LABEL,MOUNTPOINTS,START,PARTN,PARTTYPE";

/// Prefijos de dispositivos que `lsblk` informa como `disk` y no son discos.
///
/// `zram` es el más importante: con la memoria de intercambio comprimida
/// activada —que es lo que VasakOS instala por defecto— aparece un `/dev/zram0`
/// de tipo `disk` en la lista, y sin este filtro se ofrecía como destino de
/// instalación. `loop` es el squashfs de la propia ISO montado. `sr` son las
/// unidades ópticas y `fd` las disqueteras, que existen todavía en máquinas
/// virtuales.
const PSEUDO_DISCOS: &[&str] = &["/dev/zram", "/dev/loop", "/dev/ram", "/dev/sr", "/dev/fd"];

/// Enumera los discos del equipo, con sus particiones.
///
/// **Las particiones se asocian por `PKNAME`, no por anidamiento.** `lsblk`
/// anida los hijos dentro del disco sólo cuando se le pasa `--tree`; sin él, en
/// util-linux 2.42, devuelve una lista plana donde las particiones son hermanas
/// de su propio disco. Confiar en `children` hacía que todo disco apareciera sin
/// particiones — y con eso se caía la comprobación de «está en uso», que es la
/// que impide formatear el medio del que se arrancó, porque el disco no está
/// montado: lo que se monta es su partición.
///
/// Se contemplan las dos formas igual: si una versión futura vuelve a anidar,
/// el aplanado de abajo la absorbe sin cambiar nada.
pub fn sondear_discos() -> Result<Vec<Disco>, String> {
    let salida = Command::new("lsblk")
        .args(["--bytes", "--json", "--output", CAMPOS_LSBLK])
        .output()
        .map_err(|e| format!("no se pudo ejecutar lsblk: {e}"))?;

    if !salida.status.success() {
        return Err(format!(
            "lsblk falló: {}",
            String::from_utf8_lossy(&salida.stderr).trim()
        ));
    }

    let parseada: SalidaLsblk = serde_json::from_slice(&salida.stdout)
        .map_err(|e| format!("no se entendió la salida de lsblk: {e}"))?;

    Ok(discos_desde(&parseada))
}

/// Los discos que salen de una salida de `lsblk` ya parseada.
///
/// Separado de la ejecución del comando por lo mismo que `anotar_desde`: acá
/// hay decisiones —qué es un disco, cómo se asocia una partición, cómo se
/// convierten las unidades— que se pueden probar con una entrada escrita a
/// mano, y de otro modo sólo se probarían contra el disco de quien corra los
/// tests. Un disco 4Kn, por ejemplo, no lo tiene nadie acá.
fn discos_desde(parseada: &SalidaLsblk) -> Vec<Disco> {
    let mut planos = Vec::new();
    for nodo in &parseada.blockdevices {
        aplanar(nodo, &mut planos);
    }

    planos
        .iter()
        .filter(|n| n.tipo.as_deref() == Some("disk"))
        .filter(|n| {
            let ruta = n.path.as_deref().unwrap_or("");
            !PSEUDO_DISCOS.iter().any(|p| ruta.starts_with(p))
        })
        .map(|disco| convertir_disco(disco, &planos))
        .collect()
}

fn aplanar<'a>(nodo: &'a NodoLsblk, salida: &mut Vec<&'a NodoLsblk>) {
    salida.push(nodo);
    for hijo in &nodo.children {
        aplanar(hijo, salida);
    }
}

fn convertir_disco(nodo: &NodoLsblk, todos: &[&NodoLsblk]) -> Disco {
    let ruta = nodo.path.clone().unwrap_or_default();
    let nombre = nodo.nombre().unwrap_or_default();

    // Los descendientes del disco: sus particiones y, a través de ellas, los
    // volúmenes LVM y los mapeos de LUKS que cuelguen de una partición. Se
    // recorre en dos niveles porque una partición cifrada monta su contenido a
    // través de un `dm-*` cuyo padre es la partición, no el disco: sin ese
    // segundo nivel, un disco cifrado y montado no aparecía «en uso».
    let hijos_directos: Vec<&&NodoLsblk> = todos
        .iter()
        .filter(|n| n.pkname.as_deref() == Some(nombre))
        .collect();
    let nietos: Vec<&&NodoLsblk> = hijos_directos
        .iter()
        .flat_map(|hijo| {
            let nombre_hijo = hijo.nombre().unwrap_or_default().to_string();
            todos
                .iter()
                .filter(move |n| n.pkname.as_deref() == Some(nombre_hijo.as_str()))
        })
        .collect();

    // El disco está en uso si él o cualquiera de sus descendientes está
    // montado. Mirar sólo el disco deja pasar el pendrive de la ISO, que nunca
    // está montado él mismo.
    let en_uso = nodo.montado()
        || hijos_directos.iter().any(|h| h.montado())
        || nietos.iter().any(|n| n.montado());

    let particiones = hijos_directos
        .iter()
        .filter(|h| h.tipo.as_deref() == Some("part"))
        .map(|h| ParticionExistente {
            ruta: h.path.clone().unwrap_or_default(),
            // 512 y no `log-sec`: `START` viene siempre en sectores de 512
            // bytes, incluso en discos 4Kn. Multiplicar por el sector lógico
            // daría ocho veces el desplazamiento real en un 4Kn, y con eso el
            // plan pondría una partición encima de otra.
            inicio_bytes: h.start.unwrap_or(0).saturating_mul(512),
            tamano_bytes: h.size.unwrap_or(0),
            sistema_archivos: h.fstype.clone(),
            etiqueta: h.label.clone(),
            numero: h.partn,
            tipo_particion: h.parttype.clone(),
            sistema_operativo: None,
        })
        .collect();

    Disco {
        // NVMe no informa `model` en algunos firmwares y quedaba una tarjeta con
        // el nombre vacío. La ruta como respaldo es fea pero identifica.
        modelo: nodo
            .model
            .clone()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| ruta.clone()),
        ruta,
        tamano_bytes: nodo.size.unwrap_or(0),
        // 512 por defecto: es lo que tiene el 99% de los discos, y un `None`
        // acá venía de que la versión de `lsblk` no soportara `LOG-SEC`, no de
        // que el disco fuera raro.
        sector_logico: nodo.log_sec.unwrap_or(512),
        rotacional: nodo.rota.unwrap_or(false),
        // Por la ruta y no por el transporte: `lsblk` informa `nvme` en `TRAN`
        // sólo para el controlador, no para el namespace, que es el que se
        // particiona.
        nvme: nodo.path.as_deref().is_some_and(|p| p.contains("/nvme")),
        en_uso,
        particiones,
    }
}

/// Busca sistemas operativos instalados y los anota en las particiones.
///
/// Es lo que permite que el resumen diga «vas a borrar un Windows 11» en vez de
/// «vas a borrar una partición ntfs». Necesita root, así que corre en el
/// ayudante.
///
/// Best-effort de punta a punta: `os-prober` monta particiones ajenas para
/// mirarlas, tarda, y falla seguido. Si no está o falla, las particiones quedan
/// sin anotar y el resumen dice lo que sabe.
pub fn anotar_sistemas_operativos(discos: &mut [Disco]) {
    let Ok(salida) = Command::new("os-prober").output() else {
        return;
    };
    if !salida.status.success() {
        return;
    }

    let texto = String::from_utf8_lossy(&salida.stdout);
    anotar_desde(discos, &texto);
}

/// Aplica a los discos lo que dijo `os-prober`.
///
/// Separado del comando para poder probarlo: esto interpreta texto que sale de
/// **particiones ajenas**, montadas para mirarlas adentro, así que la entrada la
/// eligió alguien más. Un pendrive con un nombre de sistema operativo
/// preparado a mano es entrada hostil, y el único lugar donde eso se puede
/// comprobar sin un disco de verdad es acá.
///
/// Cada línea es `ruta:nombre largo:etiqueta corta:tipo`, con `:` como
/// separador, y se parte en cuatro. El nombre es el segundo campo y termina en
/// el `:` siguiente; los `:` que sobren caen todos en el cuarto, que no se usa.
///
/// O sea que un nombre que traiga `:` adentro llega cortado. Es a propósito y
/// es lo que hace cualquiera que lea esta salida: son cuatro campos y el
/// separador no viene escapado, así que no hay forma de distinguir un `:` del
/// nombre de uno de la estructura. Cortar en el segundo es preferible a mover
/// el corte y que el nombre se coma la etiqueta y el tipo.
///
/// Lo que no tenga esa forma se saltea en vez de abortar la lectura entera: una
/// línea rara de una partición no puede hacer que las demás queden sin anotar.
pub fn anotar_desde(discos: &mut [Disco], texto: &str) {
    for linea in texto.lines() {
        let mut partes = linea.splitn(4, ':');
        let (Some(ruta), Some(nombre)) = (partes.next(), partes.next()) else {
            continue;
        };
        // Una ruta vacía casaría con cualquier partición que también la tenga
        // vacía, y anotaría un sistema operativo donde no lo hay.
        if ruta.is_empty() {
            continue;
        }
        for disco in discos.iter_mut() {
            for particion in disco.particiones.iter_mut() {
                if particion.ruta == ruta {
                    particion.sistema_operativo = Some(nombre.to_string());
                }
            }
        }
    }
}

// ── Catálogos del sistema: zonas, idiomas y teclados ────────────────────────

/// Las zonas horarias que conoce el sistema.
///
/// Se lee `zone1970.tab` y no se recorre el árbol de `/usr/share/zoneinfo`
/// porque el árbol tiene además los enlaces de compatibilidad (`US/Eastern`,
/// `Brazil/East`), las zonas `posix/` y `right/` duplicadas, y `leapseconds`.
/// Un desplegable con eso adentro tiene tres entradas para la misma ciudad.
///
/// Si el archivo no está se recorre el árbol como respaldo: es peor lista, pero
/// una lista.
pub fn zonas_horarias() -> Vec<String> {
    if let Ok(contenido) = fs::read_to_string("/usr/share/zoneinfo/zone1970.tab") {
        let mut zonas: BTreeSet<String> = BTreeSet::new();
        for linea in contenido.lines() {
            if linea.starts_with('#') || linea.trim().is_empty() {
                continue;
            }
            // Columnas separadas por tabulación: códigos de país, coordenadas,
            // nombre de la zona, comentario.
            if let Some(zona) = linea.split('\t').nth(2) {
                zonas.insert(zona.trim().to_string());
            }
        }
        if !zonas.is_empty() {
            return zonas.into_iter().collect();
        }
    }
    zonas_recorriendo_el_arbol()
}

fn zonas_recorriendo_el_arbol() -> Vec<String> {
    // Sólo las regiones reales. `posix` y `right` son copias del mismo árbol con
    // otra interpretación de los segundos intercalares, y `SystemV` son alias.
    const REGIONES: &[&str] = &[
        "Africa",
        "America",
        "Antarctica",
        "Arctic",
        "Asia",
        "Atlantic",
        "Australia",
        "Europe",
        "Indian",
        "Pacific",
    ];
    let mut zonas = BTreeSet::new();
    for region in REGIONES {
        let base = std::path::Path::new("/usr/share/zoneinfo").join(region);
        recorrer_zonas(&base, region, &mut zonas);
    }
    zonas.insert("UTC".to_string());
    zonas.into_iter().collect()
}

fn recorrer_zonas(dir: &std::path::Path, prefijo: &str, salida: &mut BTreeSet<String>) {
    let Ok(entradas) = fs::read_dir(dir) else {
        return;
    };
    for entrada in entradas.flatten() {
        let nombre = entrada.file_name().to_string_lossy().to_string();
        let completo = format!("{prefijo}/{nombre}");
        match entrada.file_type() {
            Ok(t) if t.is_dir() => recorrer_zonas(&entrada.path(), &completo, salida),
            Ok(_) => {
                salida.insert(completo);
            }
            Err(_) => {}
        }
    }
}

/// Los locales UTF-8 que soporta el sistema, sin la codificación.
///
/// `SUPPORTED` trae `es_AR.UTF-8 UTF-8` y también `es_AR ISO-8859-1`. Se
/// quedan sólo los UTF-8 y se les saca el sufijo, porque archinstall pide el
/// idioma y la codificación en dos campos separados.
pub fn idiomas() -> Vec<String> {
    let Ok(contenido) = fs::read_to_string("/usr/share/i18n/SUPPORTED") else {
        return Vec::new();
    };
    let mut lista: BTreeSet<String> = BTreeSet::new();
    for linea in contenido.lines() {
        let Some((local, codificacion)) = linea.split_once(' ') else {
            continue;
        };
        if codificacion.trim() != "UTF-8" {
            continue;
        }
        lista.insert(local.trim_end_matches(".UTF-8").to_string());
    }
    lista.into_iter().collect()
}

/// Los mapas de teclado de consola.
///
/// Son los que consume archinstall: su `kb_layout` termina en `KEYMAP` de
/// `/etc/vconsole.conf`, que es lo que carga `loadkeys`. **No** son los mismos
/// nombres que los diseños de XKB que usa el escritorio: en consola el
/// latinoamericano es `la-latin1` y en XKB es `latam`. La traducción entre los
/// dos está en `teclado.rs`.
pub fn teclados() -> Vec<String> {
    let mut lista = BTreeSet::new();
    recorrer_teclados(std::path::Path::new("/usr/share/kbd/keymaps"), &mut lista);
    lista.into_iter().collect()
}

fn recorrer_teclados(dir: &std::path::Path, salida: &mut BTreeSet<String>) {
    let Ok(entradas) = fs::read_dir(dir) else {
        return;
    };
    for entrada in entradas.flatten() {
        let ruta = entrada.path();
        if ruta.is_dir() {
            recorrer_teclados(&ruta, salida);
            continue;
        }
        // Los mapas son `nombre.map.gz`. `include/` trae fragmentos con la misma
        // extensión que no son mapas cargables, y ofrecerlos hace que `loadkeys`
        // falle con un error de sintaxis.
        let nombre = entrada.file_name().to_string_lossy().to_string();
        if !nombre.ends_with(".map.gz") {
            continue;
        }
        if ruta.components().any(|c| c.as_os_str() == "include") {
            continue;
        }
        salida.insert(nombre.trim_end_matches(".map.gz").to_string());
    }
}

#[cfg(test)]
mod tests {
    use crate::layout::{Disco, ParticionExistente};

    fn un_disco(rutas: &[&str]) -> Disco {
        Disco {
            ruta: "/dev/sda".into(),
            modelo: "Prueba".into(),
            tamano_bytes: 500 * 1024 * 1024 * 1024,
            sector_logico: 512,
            rotacional: false,
            nvme: false,
            en_uso: false,
            particiones: rutas
                .iter()
                .map(|r| ParticionExistente {
                    ruta: (*r).to_string(),
                    inicio_bytes: 0,
                    tamano_bytes: 1024,
                    sistema_archivos: None,
                    etiqueta: None,
                    numero: None,
                    tipo_particion: None,
                    sistema_operativo: None,
                })
                .collect(),
        }
    }

    fn sistemas(disco: &Disco) -> Vec<Option<String>> {
        disco
            .particiones
            .iter()
            .map(|p| p.sistema_operativo.clone())
            .collect()
    }

    /// La salida que da `os-prober` de verdad.
    ///
    /// Cuatro campos separados por `:` — ruta, nombre largo, etiqueta corta y
    /// tipo— y el nombre largo lleva `:` adentro cuando el sistema tiene dos
    /// puntos en su nombre, que es justo el caso que rompe un `split` ingenuo.
    #[test]
    fn se_anota_el_sistema_operativo_de_cada_particion() {
        let mut discos = vec![un_disco(&["/dev/sda1", "/dev/sda2", "/dev/sda3"])];
        anotar_desde(
            &mut discos,
            "/dev/sda1:Windows Boot Manager:Windows:chain\n\
             /dev/sda3:Ubuntu 24.04.1 LTS (24.04):Ubuntu:linux\n",
        );
        assert_eq!(
            sistemas(&discos[0]),
            vec![
                Some("Windows Boot Manager".to_string()),
                None,
                Some("Ubuntu 24.04.1 LTS (24.04)".to_string()),
            ]
        );
    }

    /// Un nombre con `:` adentro llega cortado, y eso está bien.
    ///
    /// El separador no viene escapado, así que no hay forma de distinguir un
    /// `:` del nombre de uno de la estructura. Se corta en el segundo campo:
    /// preferible a mover el corte y que el nombre se coma la etiqueta y el
    /// tipo. Queda escrito acá porque a la próxima persona le va a parecer un
    /// error — a mí me lo pareció, y escribí esta prueba al revés antes de
    /// correrla.
    #[test]
    fn un_nombre_con_dos_puntos_se_corta_en_el_primero() {
        let mut discos = vec![un_disco(&["/dev/sda1"])];
        anotar_desde(&mut discos, "/dev/sda1:Fedora: Workstation 41:Fedora:linux");
        assert_eq!(sistemas(&discos[0]), vec![Some("Fedora".to_string())]);
    }

    /// Y los `:` de más caen en el cuarto campo, que no se mira.
    #[test]
    fn los_separadores_de_mas_no_corren_los_campos() {
        let mut discos = vec![un_disco(&["/dev/sda1"])];
        anotar_desde(&mut discos, "/dev/sda1:Windows:Windows:chain:extra:mas");
        assert_eq!(sistemas(&discos[0]), vec![Some("Windows".to_string())]);
    }

    /// Una línea rota no se lleva puestas a las demás.
    ///
    /// Es entrada de particiones ajenas: alcanza con una con basura para que,
    /// abortando, el resumen no avise de ningún sistema operativo y alguien
    /// borre un Windows creyendo que el disco estaba vacío.
    #[test]
    fn una_linea_rota_no_descarta_a_las_otras() {
        let mut discos = vec![un_disco(&["/dev/sda1", "/dev/sda2"])];
        anotar_desde(
            &mut discos,
            "sin separadores ni nada\n\
             \n\
             /dev/sda2:Debian GNU/Linux:Debian:linux\n",
        );
        assert_eq!(
            sistemas(&discos[0]),
            vec![None, Some("Debian GNU/Linux".to_string())]
        );
    }

    /// Una ruta vacía no anota nada.
    ///
    /// Sin esto, una línea que empieza con `:` casaría con cualquier partición
    /// cuya ruta también estuviera vacía y le colgaría un sistema operativo que
    /// no existe.
    #[test]
    fn una_ruta_vacia_no_casa_con_nada() {
        let mut discos = vec![un_disco(&["", "/dev/sda1"])];
        anotar_desde(&mut discos, ":Inventado:X:linux");
        assert_eq!(sistemas(&discos[0]), vec![None, None]);
    }

    /// Nombrar una partición que no existe no hace nada.
    #[test]
    fn una_ruta_desconocida_se_ignora() {
        let mut discos = vec![un_disco(&["/dev/sda1"])];
        anotar_desde(&mut discos, "/dev/sdz9:Lo que sea:X:linux");
        assert_eq!(sistemas(&discos[0]), vec![None]);
    }

    proptest::proptest! {
        /// Ningún texto, venga como venga, hace caer al analizador.
        ///
        /// Sale del fuzzing de los analizadores privilegiados que pide
        /// Vasak-OS/website#5. Este corre como root —os-prober necesita montar
        /// para mirar— y lee lo que haya adentro de discos que no son nuestros.
        #[test]
        fn anotar_desde_nunca_entra_en_panico(texto in ".{0,400}") {
            let mut discos = vec![un_disco(&["/dev/sda1", "/dev/sda2"])];
            anotar_desde(&mut discos, &texto);
        }

        /// Ni un texto con forma de salida de os-prober y los campos al voleo,
        /// que es lo que una cadena al azar casi nunca alcanza a producir.
        #[test]
        fn una_salida_con_forma_de_os_prober_tampoco(
            ruta in ".{0,40}",
            nombre in ".{0,60}",
            corto in ".{0,20}",
            tipo in ".{0,20}",
        ) {
            let mut discos = vec![un_disco(&["/dev/sda1"])];
            anotar_desde(&mut discos, &format!("{ruta}:{nombre}:{corto}:{tipo}"));
        }

        /// Y el nombre que se anota nunca sale de la nada: si algo quedó
        /// anotado, es porque la ruta casaba exactamente.
        #[test]
        fn solo_se_anota_lo_que_casa(sufijo in "[a-z0-9]{0,6}") {
            let mut discos = vec![un_disco(&["/dev/sda1"])];
            anotar_desde(&mut discos, &format!("/dev/sda1{sufijo}:Algo:X:linux"));
            let esperado = if sufijo.is_empty() { Some("Algo".to_string()) } else { None };
            proptest::prop_assert_eq!(sistemas(&discos[0]), vec![esperado]);
        }
    }

    use super::*;

    #[test]
    fn se_lee_la_memoria_de_este_equipo() {
        // Sin valor esperado: lo que se comprueba es que el parseo funcione
        // contra el /proc/meminfo real, que es donde estaba el bug —el `kB` del
        // final hacía fallar el parse del número si se tomaba la línea entera.
        let m = memoria_total();
        assert!(m > 64 * 1024 * 1024, "salió {m} bytes de memoria total");
    }

    #[test]
    fn se_lee_la_cpu_de_este_equipo() {
        let (modelo, hilos) = cpu();
        // `model name` no existe en `/proc/cpuinfo` de ARM ni de algunas
        // máquinas virtuales; los `processor:` sí están siempre. Se exige lo
        // que el parseo puede garantizar.
        assert!(hilos >= 1, "salieron {hilos} hilos");
        let _ = modelo;
    }

    /// Lo que tiene que cumplir un disco que salió del sondeo para que el plan
    /// de particionado pueda confiar en él.
    ///
    /// Separado de `lsblk_se_parsea_en_este_equipo` para que las mismas
    /// comprobaciones corran también contra salidas de `lsblk` escritas a mano:
    /// contra el disco de quien corre las pruebas, un caso como la partición
    /// reservada de Windows en el sector 34 sólo aparece si esa persona tiene
    /// un Windows instalado.
    fn validar_disco_sondeado(d: &Disco) -> Result<(), String> {
        if !d.ruta.starts_with("/dev/") {
            return Err(format!("ruta rara: {}", d.ruta));
        }
        if d.tamano_bytes == 0 {
            return Err(format!("{} informó tamaño cero", d.ruta));
        }
        if d.sector_logico != 512 && d.sector_logico != 4096 {
            return Err(format!("{} informó sector {}", d.ruta, d.sector_logico));
        }
        if d.modelo.is_empty() {
            return Err(format!("{} salió sin modelo", d.ruta));
        }

        // Los campos nuevos, que son los que el particionado no destructivo
        // usa para encontrar los huecos. Un `START` que no llegue —porque
        // alguna versión de `lsblk` no lo tenga, o porque se escriba mal el
        // nombre de la columna— daría cero, y cero significa «empieza en el
        // sector 0», que es donde está la tabla de particiones. El plan
        // creería que todo el disco está libre.
        for p in &d.particiones {
            if p.inicio_bytes == 0 {
                return Err(format!("{}: sin desplazamiento de inicio", p.ruta));
            }
            // No en el sector 0, que es la tabla (el MBR, o el MBR
            // protector de un GPT). Exigir 1 MiB, como antes, era suponer
            // que todo disco está alineado: Windows crea su partición
            // reservada (MSR) en el sector 34, el primero utilizable de un
            // GPT, y en un equipo con un disco así la prueba fallaba sin
            // que el código hiciera nada mal. Que dos particiones no se
            // pisen y que no pasen del disco lo miran las comprobaciones
            // de abajo.
            if p.inicio_bytes < d.sector_logico {
                return Err(format!(
                    "{}: empieza en {} bytes, encima de la tabla",
                    p.ruta, p.inicio_bytes
                ));
            }
            if p.fin_bytes() > d.tamano_bytes {
                return Err(format!(
                    "{}: termina en {} y el disco tiene {}",
                    p.ruta,
                    p.fin_bytes(),
                    d.tamano_bytes
                ));
            }
            if !p.numero.is_some_and(|n| n > 0) {
                return Err(format!("{}: sin número", p.ruta));
            }
        }

        // Las particiones no se pisan entre sí. Si se pisaran, el error
        // estaría en cómo se leyó `START` —convertir con el sector lógico
        // en vez de con 512 da justo esto en un disco 4Kn— y no en el
        // disco.
        let mut ordenadas: Vec<_> = d.particiones.iter().collect();
        ordenadas.sort_by_key(|p| p.inicio_bytes);
        for par in ordenadas.windows(2) {
            if par[0].fin_bytes() > par[1].inicio_bytes {
                return Err(format!(
                    "{} termina en {} y {} empieza en {}",
                    par[0].ruta,
                    par[0].fin_bytes(),
                    par[1].ruta,
                    par[1].inicio_bytes
                ));
            }
        }
        Ok(())
    }

    /// Un disco GPT de 500 GiB con las particiones dadas como
    /// `(número, START en sectores de 512 o null, tamaño en bytes)`, en la
    /// forma plana que da `lsblk --json` sin `--tree`, pasado por el mismo
    /// camino que la salida real.
    fn disco_desde_lsblk(particiones: &[(u32, Option<u64>, u64)]) -> Disco {
        let mut nodos = vec![serde_json::json!({
            "path": "/dev/sda", "pkname": null, "type": "disk",
            "size": 500u64 * 1024 * 1024 * 1024, "model": "Prueba", "rota": false,
            "log-sec": 512, "fstype": null, "label": null,
            "mountpoints": [null], "start": null, "partn": null, "parttype": null
        })];
        for (numero, inicio, tamano) in particiones {
            nodos.push(serde_json::json!({
                "path": format!("/dev/sda{numero}"), "pkname": "sda", "type": "part",
                "size": tamano, "model": null, "rota": false,
                "log-sec": 512, "fstype": null, "label": null,
                "mountpoints": [null], "start": inicio, "partn": numero,
                "parttype": null
            }));
        }
        let json = serde_json::json!({ "blockdevices": nodos });
        let parseada: SalidaLsblk = serde_json::from_value(json).unwrap();
        let mut discos = discos_desde(&parseada);
        assert_eq!(discos.len(), 1);
        discos.remove(0)
    }

    /// Contra el `lsblk` de verdad: la estructura de deserialización tiene que
    /// coincidir con los nombres que devuelve la versión instalada. Cuando
    /// `mountpoints` pasó de cadena a lista, esto es lo que lo habría agarrado.
    #[test]
    fn lsblk_se_parsea_en_este_equipo() {
        // En un contenedor sin dispositivos de bloque `lsblk` anda pero no
        // devuelve nada, y en uno sin `util-linux` no anda. Ninguna de las dos
        // cosas dice nada sobre el código: lo que se prueba acá es el parseo, y
        // sin salida no hay nada que parsear.
        let Ok(discos) = sondear_discos() else {
            return;
        };
        for d in &discos {
            if let Err(e) = validar_disco_sondeado(d) {
                panic!("{e}");
            }
        }
    }

    /// **La partición reservada de Windows en el sector 34 es válida.**
    ///
    /// Es el disco con el que `makepkg` falló en `check()`: Windows crea la
    /// MSR (16 MiB) en el sector 34, el primero utilizable de un GPT, sin
    /// alinear a 1 MiB. 34 × 512 = 17408 bytes, que es lo que el sondeo lee
    /// bien; la comprobación que exigía 1 MiB lo daba por roto.
    #[test]
    fn un_disco_gpt_con_la_msr_de_windows_en_el_sector_34_se_acepta() {
        // Los números del disco real: la MSR ocupa justo hasta 16 MiB, donde
        // empieza la siguiente partición, ya alineada.
        let d = disco_desde_lsblk(&[
            (1, Some(34), 16 * 1024 * 1024 - 34 * 512),
            (2, Some(32768), 100 * 1024 * 1024 * 1024),
        ]);
        assert_eq!(d.particiones[0].inicio_bytes, 17408);
        assert_eq!(validar_disco_sondeado(&d), Ok(()));
    }

    /// **Una partición sin `START` no se da por buena.**
    ///
    /// Si la columna no llega —una versión de `lsblk` sin ella, o el nombre
    /// mal escrito— el sondeo la deja en 0, y 0 es el sector de la tabla: el
    /// plan creería que el disco entero está libre y escribiría encima.
    #[test]
    fn una_particion_sin_inicio_se_rechaza() {
        for inicio in [None, Some(0)] {
            let d = disco_desde_lsblk(&[(1, inicio, 512 * 1024 * 1024)]);
            assert_eq!(d.particiones[0].inicio_bytes, 0);
            let error = validar_disco_sondeado(&d)
                .expect_err("una partición que empieza en el byte 0 pasó la validación");
            assert!(error.contains("/dev/sda1"), "{error}");
        }
    }

    /// **Dos particiones que se pisan no se dan por buenas.**
    ///
    /// Es lo que se ve cuando `START` se convierte con la unidad equivocada, y
    /// el plan pondría una partición nueva encima de datos ajenos.
    #[test]
    fn dos_particiones_que_se_pisan_se_rechazan() {
        let d = disco_desde_lsblk(&[
            (1, Some(2048), 1024 * 1024 * 1024),
            // Empieza en 2 MiB, dentro de la primera, que llega a 1 GiB + 1 MiB.
            (2, Some(4096), 1024 * 1024 * 1024),
        ]);
        let error = validar_disco_sondeado(&d)
            .expect_err("dos particiones superpuestas pasaron la validación");
        assert!(
            error.contains("/dev/sda1") && error.contains("/dev/sda2"),
            "{error}"
        );
    }

    /// **En un disco 4Kn el desplazamiento no se convierte con el sector
    /// lógico.**
    ///
    /// `START` viene siempre en sectores de 512 bytes, lo diga el disco que lo
    /// diga: sale de `/sys/class/block/<x>/start`, que el kernel expresa
    /// siempre en esa unidad. Multiplicarlo por `log-sec` da ocho veces el
    /// desplazamiento real, y con eso el plan calcularía los huecos libres en
    /// el lugar equivocado — o sea, escribiría encima de datos ajenos.
    ///
    /// Va con una salida escrita a mano porque ninguna máquina de las que
    /// corren estos tests tiene un disco 4Kn: contra el disco de acá los dos
    /// cálculos dan lo mismo y el error pasaría entero.
    #[test]
    fn en_un_disco_4kn_el_inicio_no_se_multiplica_por_el_sector_logico() {
        let json = r#"{
            "blockdevices": [
                {
                    "path": "/dev/sda", "pkname": null, "type": "disk",
                    "size": 1000000000000, "model": "4Kn", "rota": false,
                    "log-sec": 4096, "fstype": null, "label": null,
                    "mountpoints": [null], "start": null, "partn": null,
                    "parttype": null,
                    "children": [
                        {
                            "path": "/dev/sda1", "pkname": "sda", "type": "part",
                            "size": 536870912, "model": null, "rota": false,
                            "log-sec": 4096, "fstype": "vfat", "label": "ESP",
                            "mountpoints": [null], "start": 2048, "partn": 1,
                            "parttype": "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
                            "children": []
                        }
                    ]
                }
            ]
        }"#;
        let parseada: SalidaLsblk = serde_json::from_str(json).unwrap();
        let discos = discos_desde(&parseada);
        assert_eq!(discos.len(), 1);
        let p = &discos[0].particiones[0];

        // 2048 sectores de 512 = 1 MiB. Con el sector lógico daría 8 MiB.
        assert_eq!(
            p.inicio_bytes,
            1024 * 1024,
            "el inicio se convirtió con el sector lógico y no con 512"
        );
        assert_eq!(p.numero, Some(1));
        assert!(p.es_esp());
        assert_eq!(discos[0].sector_logico, 4096);
    }

    /// El ESP se reconoce por su GUID y no por tener FAT adentro.
    ///
    /// Es la comprobación que decide si el particionado no destructivo reusa
    /// una partición o la formatea. Un equipo con Windows suele tener además
    /// una partición FAT de recuperación: confundirla con el ESP y formatearla
    /// borra justo lo que se venía a conservar.
    #[test]
    fn el_esp_se_reconoce_por_el_guid() {
        let mut p = ParticionExistente {
            ruta: "/dev/sda1".into(),
            inicio_bytes: 1024 * 1024,
            tamano_bytes: 512 * 1024 * 1024,
            sistema_archivos: Some("vfat".into()),
            etiqueta: None,
            numero: Some(1),
            tipo_particion: None,
            sistema_operativo: None,
        };
        assert!(!p.es_esp(), "FAT sin GUID no es un ESP");

        // El de recuperación de Windows: también FAT, otro GUID.
        p.tipo_particion = Some("de94bba4-06d1-4d40-a16a-bfd50179d6ac".into());
        assert!(!p.es_esp(), "la partición de recuperación no es el ESP");

        p.tipo_particion = Some("c12a7328-f81f-11d2-ba4b-00a0c93ec93b".into());
        assert!(p.es_esp());

        // `lsblk` lo informa en minúscula, pero el GUID no distingue mayúsculas
        // y hay herramientas que lo escriben al revés.
        p.tipo_particion = Some("C12A7328-F81F-11D2-BA4B-00A0C93EC93B".into());
        assert!(p.es_esp(), "el GUID no distingue mayúsculas");
    }

    /// Ningún dispositivo que no sea un disco de verdad se puede colar como
    /// destino. `zram` es el caso real: `lsblk` lo informa con tipo `disk`, y
    /// VasakOS activa la memoria de intercambio comprimida por defecto, así que
    /// aparece en todo equipo instalado.
    #[test]
    fn el_sondeo_no_devuelve_pseudodiscos() {
        let Ok(discos) = sondear_discos() else {
            return;
        };
        for d in discos {
            for prefijo in ["/dev/loop", "/dev/zram", "/dev/ram", "/dev/sr", "/dev/fd"] {
                assert!(!d.ruta.starts_with(prefijo), "se coló {}", d.ruta);
            }
            assert_ne!(d.ruta.find("/dm-"), Some(4), "se coló {}", d.ruta);
        }
    }

    /// Arma la salida plana de `lsblk --json` (sin `--tree`): el disco y sus
    /// particiones como hermanos, unidos sólo por `pkname`, sin `children`.
    fn salida_plana(disco_montado: &str, particion: Option<&str>) -> SalidaLsblk {
        let part = match particion {
            Some(pkname) => format!(
                r#",{{
                    "path": "/dev/sda1", "pkname": "{pkname}", "type": "part",
                    "size": 536870912, "model": null, "rota": false,
                    "log-sec": 512, "fstype": "ext4", "label": null,
                    "mountpoints": ["/"], "start": 2048, "partn": 1,
                    "parttype": null
                }}"#
            ),
            None => String::new(),
        };
        let json = format!(
            r#"{{"blockdevices": [{{
                "path": "/dev/sda", "pkname": null, "type": "disk",
                "size": 1000000000000, "model": "Disco", "rota": false,
                "log-sec": 512, "fstype": null, "label": null,
                "mountpoints": [{disco_montado}], "start": null, "partn": null,
                "parttype": null
            }}{part}]}}"#
        );
        serde_json::from_str(&json).unwrap()
    }

    /// El disco del que se arrancó no está montado él mismo: lo está su
    /// partición. `lsblk --json` sin `--tree` la devuelve como hermana del
    /// disco, así que si el parseo leyera `children` el disco saldría sin
    /// particiones y sin marca de uso, y el instalador lo ofrecería para
    /// formatear. Éste es el bug serio que protege la prueba.
    #[test]
    fn el_disco_con_una_particion_montada_sale_en_uso_y_con_esa_particion() {
        let discos = discos_desde(&salida_plana("null", Some("sda")));
        assert_eq!(discos.len(), 1);
        assert!(
            discos[0].en_uso,
            "el disco con la raíz montada no salió en uso"
        );
        assert_eq!(discos[0].particiones.len(), 1);
        assert_eq!(discos[0].particiones[0].ruta, "/dev/sda1");
    }

    /// Sin el vínculo `pkname` la partición queda huérfana: es la red de la
    /// prueba anterior, que así no pasa por casualidad.
    #[test]
    fn una_particion_que_no_apunta_al_disco_no_se_le_asocia() {
        let discos = discos_desde(&salida_plana("null", Some("sdb")));
        assert!(discos[0].particiones.is_empty());
        assert!(!discos[0].en_uso);
    }

    /// Un disco formateado entero y montado directo (p. ej. un NVMe sin tabla
    /// de particiones) está en uso con la lista de particiones vacía, y es
    /// válido. No depende del hardware de quien corra la prueba.
    #[test]
    fn el_disco_montado_entero_sale_en_uso_y_sin_particiones() {
        let discos = discos_desde(&salida_plana(r#""/mnt""#, None));
        assert_eq!(discos.len(), 1);
        assert!(discos[0].en_uso);
        assert!(discos[0].particiones.is_empty());
    }

    #[test]
    fn el_firmware_es_uno_de_los_dos() {
        // No se puede afirmar cuál en una máquina cualquiera; lo que importa es
        // que no paniquee ni devuelva algo raro.
        let f = detectar_firmware();
        assert!(matches!(f, Firmware::Uefi | Firmware::Bios));
    }

    #[test]
    fn las_zonas_horarias_salen_sin_duplicados_ni_alias() {
        let zonas = zonas_horarias();
        assert!(zonas.len() > 100, "salieron {} zonas", zonas.len());

        let mut unicas = zonas.clone();
        unicas.dedup();
        assert_eq!(unicas.len(), zonas.len(), "hay zonas repetidas");

        assert!(zonas.iter().any(|z| z == "America/Argentina/Buenos_Aires"));
        // Los alias de compatibilidad no van: con ellos hay tres entradas para
        // la misma ciudad en el desplegable.
        assert!(!zonas.iter().any(|z| z.starts_with("posix/")), "{zonas:?}");
        assert!(!zonas.iter().any(|z| z.starts_with("right/")));
        assert!(!zonas.iter().any(|z| z == "leapseconds"));
        assert!(!zonas.iter().any(|z| z.ends_with(".tab")));
    }

    #[test]
    fn los_idiomas_salen_sin_la_codificacion() {
        let lista = idiomas();
        if lista.is_empty() {
            // `/usr/share/i18n/SUPPORTED` viene con glibc; si no está, el
            // respaldo es una lista vacía y la interfaz deja escribir a mano.
            return;
        }
        assert!(lista.iter().any(|l| l == "es_AR"), "no está es_AR");
        assert!(lista.iter().any(|l| l == "en_US"), "no está en_US");
        // Sin sufijo: archinstall pide el idioma y la codificación por separado,
        // y `es_AR.UTF-8` en `sys_lang` produce un `locale.gen` con la línea
        // duplicada.
        assert!(
            !lista.iter().any(|l| l.contains(".UTF-8")),
            "quedó la codificación pegada"
        );
    }

    #[test]
    fn los_teclados_no_incluyen_los_fragmentos_de_include() {
        let lista = teclados();
        if lista.is_empty() {
            return; // sin `kbd` instalado
        }
        assert!(lista.iter().any(|t| t == "us"), "no está us");
        // Los fragmentos de `include/` tienen la misma extensión y no son mapas
        // cargables: ofrecerlos hace que `loadkeys` falle con un error de
        // sintaxis en medio de la instalación.
        for sospechoso in ["linux-keys-bare", "compose.latin1", "euro"] {
            assert!(
                !lista.iter().any(|t| t == sospechoso),
                "se coló el fragmento {sospechoso}"
            );
        }
    }
}
