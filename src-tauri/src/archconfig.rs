//! Traducción del plan de la interfaz al JSON que come archinstall.
//!
//! archinstall se maneja con **dos** archivos: `user_configuration.json` con
//! todo lo que no es secreto, y `user_credentials.json` con las contraseñas. La
//! separación es suya, no nuestra, y viene bien: el primero se puede dejar en el
//! sistema instalado como constancia de cómo se instaló, el segundo se borra.
//!
//! Este módulo es la frontera con archinstall. Todo lo que sabe de su esquema
//! —los nombres de las claves, que `Grub` va con mayúscula, que los tamaños son
//! objetos con unidad y sector— está acá y en ningún otro lado. Cuando
//! archinstall cambie de versión mayor, es el único archivo que hay que revisar.
//!
//! Lo que **no** hace: la post-configuración de VasakOS. Eso vive en el plugin
//! de Python (`plugin/vasakos.py`), enganchado a los ganchos que archinstall
//! define para eso, y no en una lista de comandos de shell dentro del JSON. Un
//! `custom_commands: ["sed -i ..."]` es código sin tests, sin manejo de errores
//! y sin forma de saber cuál de los quince falló.

use std::path::Path;

use serde_json::{json, Value};

use crate::complementos::Aporte;
use crate::layout::{Accion, Firmware, ParticionPlaneada, Plan};
use crate::protocol::PlanInstalacion;

/// Nombre del repositorio propio en el `pacman.conf` del sistema instalado.
const REPO_NOMBRE: &str = "vasakos";

/// El espejo del repositorio.
///
/// Va acá y no en `paquetes.txt` porque no es un dato editable: si el repo se
/// muda, el instalador viejo tiene que seguir sabiendo bajar `vasakos-mirrorlist`,
/// que es el paquete que después toma el relevo con la lista real de espejos.
///
/// **El orden de los componentes no es el de Arch.** Arch usa
/// `$repo/os/$arch`; el repositorio de VasakOS sirve `repo/$arch/$repo`, que es
/// lo que dice `vasakos-mirrorlist` y lo que publica `repository-script`. Con el
/// orden de Arch, `pacstrap` recibe un 404 en cada paquete `vasak-*` y la
/// instalación muere en el paso del escritorio — **después** de haber formateado
/// el disco. Hay un test que compara esta cadena con la del paquete de espejos.
const REPO_URL: &str = "https://repo.vasak.net.ar/repo/$arch/$repo";

/// Servicios que se habilitan en el sistema instalado.
///
/// Son de **sistema**. Los de usuario (el llavero, el agente de polkit, el
/// daemon de notificaciones) los habilitan sus propios paquetes con enlaces a
/// `graphical-session.target.wants`, así que no van acá — y ponerlos los haría
/// fallar, porque `systemctl enable` sin `--user` no los encuentra.
const SERVICIOS: &[&str] = &[
    // El display manager. Sin esto el sistema arranca a una consola de texto y
    // el escritorio no aparece nunca: es el único servicio del que depende que
    // la instalación parezca haber funcionado.
    "greetd",
    "NetworkManager",
    // `bluetooth` va fijo: `bluez` lo arrastra siempre el metapaquete
    // `vasakos-desktop`, así que la unidad existe en toda instalación y
    // `systemctl enable bluetooth` nunca se queda sin nada que habilitar. Estuvo
    // fuera de esta lista mientras bluez dependía de detectar un adaptador —ahí
    // `enable_service` lanzaba `ServiceException` en un equipo sin Bluetooth, con
    // el disco ya formateado—, pero esa condición desapareció al volver bluez
    // incondicional. La decisión de producto es que el Bluetooth venga de fábrica.
    "bluetooth",
    // Hora por red. `timedatectl set-ntp` en el chroot no alcanza: escribe el
    // estado pero el servicio tiene que quedar habilitado para el arranque.
    "systemd-timesyncd",
    "avahi-daemon",
    // Resolución de nombres. El escritorio instala `systemd-resolvconf`, que es
    // el puente para que algo que llame a `resolvconf` —un cliente de VPN, por
    // ejemplo— le hable a `systemd-resolved`. Sin el servicio habilitado ese
    // puente no lleva a ninguna parte: la VPN se conecta y no cambia el DNS.
    //
    // Va acá y no como dependencia del paquete porque habilitar un servicio del
    // sistema es una decisión de la instalación, no del empaquetado.
    "systemd-resolved",
];

/// El kernel. Uno solo, el mismo que trae la ISO.
const KERNELS: &[&str] = &["linux"];

/// Lee la lista de paquetes del archivo de datos.
///
/// Se resuelve en tiempo de ejecución y no se compila: sumar un paquete al
/// escritorio no puede obligar a recompilar el instalador.
///
/// El formato es deliberadamente tonto —un paquete por línea, `#` comenta— para
/// que el archivo se pueda leer y diferenciar con herramientas de texto contra
/// `packages.x86_64` de la ISO, que tiene la misma forma.
///
/// Desde el metapaquete `vasakos-desktop` la lista es corta: ese paquete
/// arrastra el escritorio entero por dependencia, y acá sólo queda él más el
/// kernel. El parseo sigue existiendo igual porque el archivo tiene que poder
/// crecer sin recompilar nada.
pub fn leer_paquetes(contenido: &str) -> Vec<String> {
    contenido
        .lines()
        .map(|linea| match linea.find('#') {
            Some(i) => &linea[..i],
            None => linea,
        })
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Dónde busca el archivo de paquetes, en orden.
///
/// El árbol de desarrollo primero para que `tauri dev` funcione sin instalar
/// nada, y la ruta del paquete después. Es el mismo patrón que usa `locales.rs`
/// y por la misma razón: un binario en `/usr/bin` no tiene ninguna ruta
/// relativa útil.
pub fn ruta_paquetes() -> Option<std::path::PathBuf> {
    let candidatas = [
        std::path::PathBuf::from("src-tauri/paquetes.txt"),
        std::path::PathBuf::from("paquetes.txt"),
        std::path::PathBuf::from("/usr/share/vasak-installer/paquetes.txt"),
    ];
    candidatas.into_iter().find(|c| c.is_file())
}

/// El tamaño como lo quiere archinstall: valor, unidad y el sector del disco.
///
/// El sector va adentro de cada tamaño y no una vez por disco porque así lo
/// definió archinstall. En un disco 4Kn son 4096 y no 512, y pasarle 512 le hace
/// calcular ocho veces menos espacio del que hay.
fn tamano(valor_mib: u64, sector_logico: u64) -> Value {
    json!({
        "value": valor_mib,
        "unit": "MiB",
        "sector_size": { "value": sector_logico, "unit": "B" }
    })
}

/// Convierte una partición del plan al JSON de archinstall.
fn particion(p: &ParticionPlaneada, indice: usize, sector_logico: u64) -> Value {
    json!({
        // El `obj_id` sólo tiene que ser único dentro del archivo: archinstall
        // lo usa para referenciar particiones entre secciones (el volumen LUKS
        // apunta a la suya por id). Un contador estable es preferible a un UUID
        // aleatorio porque hace que dos ejecuciones con el mismo plan produzcan
        // el mismo archivo, y eso es lo que permite compararlos cuando algo
        // falla.
        "obj_id": format!("vsk-part-{indice}"),
        // Los tres estados de archinstall que usamos, y lo que hace cada uno
        // (medido en `device_handler.py` y `filesystem.py`, no supuesto):
        //
        //   create    la crea en esta geometría y la formatea
        //   modify    la borra, la rehace igual y la formatea
        //   existing  no la toca ni la formatea; sólo la monta
        //
        // `existing` es el que permite reusar el ESP de otro sistema:
        // `partition()` filtra por `not p.exists()` antes de tocar la tabla, y
        // `_format_partitions` por `is_create_or_modify()`.
        "status": match p.accion {
            Accion::Crear => "create",
            Accion::Formatear => "modify",
            Accion::Conservar => "existing",
        },
        "type": "primary",
        "start": tamano(p.inicio_mib, sector_logico),
        "size": tamano(p.tamano_mib, sector_logico),
        "fs_type": p.sistema_archivos,
        "mountpoint": p.punto_montaje,
        "mount_options": p.opciones_montaje,
        "flags": p.banderas,
        // En las que se crean va `null`: la partición todavía no existe y
        // archinstall lo completa al crearla. Adivinar `/dev/sda1` acá se rompe
        // en NVMe, donde es `/dev/nvme0n1p1`.
        //
        // En las que ya existen es **obligatorio**: `models/device.py:904`
        // rechaza una `existing`, `modify` o `delete` sin `dev_path`. Es
        // también lo único que identifica cuál del disco es.
        "dev_path": p.ruta,
        "btrfs": p.subvolumenes
            .iter()
            .map(|(nombre, punto)| json!({ "name": nombre, "mountpoint": punto }))
            .collect::<Vec<_>>(),
    })
}

/// Arma `user_configuration.json`.
///
/// `version` viene de preguntarle a archinstall instalado, no de una constante:
/// si no coincide con la suya, archinstall avisa que el archivo es de otra
/// versión, y una constante quedaría vieja en la primera actualización.
/// La lista de paquetes que recibe archinstall: el escritorio más lo elegido.
///
/// Está aparte de [`configuracion`] porque hace falta antes: es lo que se
/// comprueba —que se pueda instalar junto— mientras el disco está todavía
/// intacto. Que las dos cosas salgan de la misma función es lo que hace que se
/// compruebe exactamente lo que se va a instalar.
///
/// Sin duplicados y en orden estable. `pacman` no se queja de un paquete
/// repetido, pero dos instalaciones con la misma elección tienen que producir el
/// mismo archivo para poder compararlos cuando algo falla.
/// De dónde salen los paquetes que recibe archinstall.
///
/// Van juntos en un struct y no como tres argumentos porque son **una sola
/// pregunta** —qué se instala— contestada desde tres lugares, y porque la
/// diferencia entre los tres importa: el escritorio es igual en toda máquina, el
/// aporte es lo que eligió esta persona, y el del hardware es lo que necesita
/// este equipo.
pub struct FuentesDePaquetes<'p> {
    /// El escritorio, tal como lo lista `paquetes.txt`.
    pub escritorio: &'p [String],
    /// Los complementos elegidos. Opcionales por diseño.
    pub aporte: &'p Aporte,
    /// Lo que esta instalación **necesita**, calculado: los controladores del
    /// hardware detectado y las fuentes del idioma elegido.
    ///
    /// No es opcional y no se pregunta, a diferencia del aporte: sin el firmware
    /// de su audio la máquina queda muda, y un sistema en japonés sin sus
    /// fuentes se ve con cuadraditos. Que un fallo instalando esto haga fallar
    /// la instalación es lo correcto.
    pub necesarios: &'p crate::hardware::Necesarios,
}

/// Las fuentes que necesita el idioma elegido para el sistema.
///
/// `noto-fonts` cubre casi todos los sistemas de escritura del mundo —del árabe
/// al devanagari— pero **no** los CJK, que van en su propio paquete por tamaño:
/// 299 MiB. Por eso salió del metapaquete, donde lo pagaba cada instalación por
/// si acaso, y por eso vuelve acá cuando de verdad hace falta.
///
/// Un sistema en japonés sin esas fuentes arranca perfectamente y muestra
/// cuadraditos en su propio menú. No es algo que se pregunte: si alguien eligió
/// japonés, necesita poder leerlo.
///
/// Se compara el prefijo del idioma y no la cadena entera porque el catálogo
/// tiene `ja_JP`, `zh_CN`, `zh_TW`, `zh_HK`, `ko_KR` y más variantes; lo que
/// decide es la lengua, no el país.
pub fn paquetes_del_idioma(idioma: &str) -> Option<&'static str> {
    const CJK: [&str; 3] = ["ja", "zh", "ko"];
    let lengua = idioma.split(['_', '.', '-']).next().unwrap_or("");
    CJK.contains(&lengua).then_some("noto-fonts-cjk")
}

pub fn paquetes_finales(fuentes: &FuentesDePaquetes<'_>) -> Vec<String> {
    let mut todos: std::collections::BTreeSet<String> =
        fuentes.escritorio.iter().cloned().collect();
    todos.extend(fuentes.aporte.paquetes.iter().cloned());
    // Los del hardware van acá y no entre los complementos, aunque los dos
    // salgan de la detección. Un complemento es opcional por diseño —el propio
    // catálogo dice que ninguno puede ser necesario— y el firmware del audio no
    // es una opción: sin él la máquina queda muda. Yendo con los paquetes del
    // sistema, un fallo instalándolos hace fallar la instalación, que es lo
    // correcto para algo sin lo cual el equipo no queda funcionando.
    todos.extend(fuentes.necesarios.paquetes.iter().cloned());
    todos.into_iter().collect()
}

pub fn configuracion(
    plan: &PlanInstalacion,
    plan_disco: &Plan,
    sector_logico: u64,
    firmware: Firmware,
    fuentes: &FuentesDePaquetes<'_>,
    version_archinstall: Option<&str>,
) -> Value {
    // Los complementos se funden acá y no en `paquetes.txt`: lo de ahí es el
    // escritorio, que es siempre el mismo; esto es lo que eligió esta persona en
    // esta instalación.
    //
    // Sin duplicados y en orden estable. `pacman` no se queja de un paquete
    // repetido, pero dos instalaciones con la misma elección tienen que producir
    // el mismo archivo para poder compararlos cuando algo falla.
    let paquetes_finales = paquetes_finales(fuentes);
    let servicios_finales: Vec<String> = {
        let mut todos: std::collections::BTreeSet<String> =
            SERVICIOS.iter().map(|s| s.to_string()).collect();
        todos.extend(fuentes.aporte.servicios.iter().cloned());
        // Los del hardware. Hoy ninguno los agrega —el único que había,
        // `bluetooth`, pasó a la lista fija al volverse incondicional su
        // paquete—, pero el punto de extensión queda para el próximo paquete que
        // llegue con su servicio sólo en ciertas máquinas.
        todos.extend(fuentes.necesarios.servicios.iter().cloned());
        todos.into_iter().collect()
    };
    let particiones = &plan_disco.particiones;
    let cifrado = particiones.iter().any(|p| p.cifrada);

    let mut disk_config = json!({
        // `default_layout` y no `manual_partitioning` aunque las particiones las
        // demos nosotras: la diferencia es que `manual_partitioning` espera que
        // las particiones **ya existan** en el disco, y las nuestras hay que
        // crearlas. El `status: "create"` de cada una es lo que lo decide.
        "config_type": "default_layout",
        "device_modifications": [{
            "device": plan.disco,
            // Borra la tabla anterior. Es el punto sin retorno.
            //
            // En `false` archinstall usa la tabla que ya está y respeta las
            // particiones marcadas `existing`. En `true` la rehace de cero y
            // todo lo demás da igual: por eso esto y las acciones de cada
            // partición salen del mismo `Plan` y no de dos lugares distintos.
            "wipe": plan_disco.borrar_disco,
            "partitions": particiones
                .iter()
                .enumerate()
                .map(|(i, p)| particion(p, i, sector_logico))
                .collect::<Vec<_>>(),
        }],
    });

    if cifrado {
        // La frase **no** va acá: va en el archivo de credenciales. Acá va sólo
        // qué se cifra.
        let ids: Vec<Value> = particiones
            .iter()
            .enumerate()
            .filter(|(_, p)| p.cifrada)
            .map(|(i, _)| json!(format!("vsk-part-{i}")))
            .collect();
        disk_config["disk_encryption"] = json!({
            "encryption_type": "luks",
            "partitions": ids,
        });
    }

    // Instantáneas: se las pedimos a archinstall en vez de armarlas después.
    //
    // `setup_btrfs_snapshot` instala snapper, le crea las configuraciones de
    // `root` y `home` y prende sus temporizadores. Lo de `snap-pac` —una
    // instantánea antes y otra después de cada transacción de pacman— viene con
    // snapper. Lo que ya **no** hace con Limine es poner las instantáneas en el
    // menú de arranque: `grub-btrfs`/`grub-btrfsd` sólo los instala con GRUB.
    // Ese menú lo arma `limine-snapper-sync` desde el plugin de
    // post-instalación (`vasakos.py`). El resto ya está escrito y probado en
    // archinstall; hacerlo por nuestra cuenta sería mantener una segunda copia
    // peor.
    //
    // Sólo se activa si hay un subvolumen `@` montado en `/`
    // (`has_default_btrfs_vols`), así que la condición de acá es la misma que
    // usa archinstall: sin btrfs esta clave no hace nada, pero tampoco molesta.
    // Se manda igual sólo cuando corresponde para que el JSON diga lo que va a
    // pasar.
    let raiz_btrfs_con_subvolumen_default = particiones.iter().any(|p| {
        p.subvolumenes
            .iter()
            .any(|(nombre, punto)| *nombre == "@" && *punto == "/")
    });
    if raiz_btrfs_con_subvolumen_default {
        disk_config["btrfs_options"] = json!({
            // «Snapper» y no «Timeshift»: es el que se integra con pacman a
            // través de `snap-pac` —una instantánea antes y otra después de
            // cada transacción— y el que `limine-snapper-sync` lee para armar
            // el menú de instantáneas de Limine sin configurar nada.
            "snapshot_config": { "type": "Snapper" },
        });
    }

    json!({
        // El idioma de **los menús de archinstall**, que no vamos a ver porque
        // corre en silencio. Se deja en inglés para que sus mensajes de error en
        // el registro sean los que aparecen en su documentación y en las
        // búsquedas: un error traducido al español es un error que no se puede
        // buscar.
        "archinstall-language": "English",
        "version": version_archinstall,
        "script": "guided",
        "silent": true,
        "debug": false,

        "hostname": plan.hostname,
        "kernels": KERNELS,
        "timezone": plan.zona_horaria,
        "ntp": plan.ntp,
        // No es una instalación offline: el paso de red de la interfaz no deja
        // seguir sin conexión, justamente porque `pacstrap` baja todo.
        "offline": false,
        // Lo que hace es saltear la espera de reflector, y la ISO no lo corre.
        "no_pkg_lookups": false,

        "locale_config": {
            "sys_lang": plan.idioma_sistema,
            // UTF-8 y nada más. Ofrecer otra codificación en 2026 es ofrecer
            // que los nombres de archivo con acentos se rompan.
            "sys_enc": "UTF-8",
            "kb_layout": plan.teclado,
        },

        "disk_config": disk_config,

        "bootloader_config": {
            // Limine y no systemd-boot ni GRUB. Limine arranca en BIOS igual
            // que GRUB —lo que descartaba a systemd-boot— y es el que tiene
            // instantáneas arrancables desde el menú. archinstall instala el
            // binario, lo copia a la ESP y crea la entrada EFI/BIOS; el menú de
            // instantáneas, el hook de overlayfs y la detección de otros
            // sistemas los arma el plugin de post-instalación (`vasakos.py`)
            // con `limine-mkinitcpio-hook` y `limine-snapper-sync`, y la
            // detección de otros SO la da `FIND_BOOTLOADERS=yes` en vez del
            // `os-prober` de GRUB.
            "bootloader": "Limine",
            "uki": false,
            "removable": false,
        },

        "mirror_config": {
            // El repositorio de VasakOS. Sin esto `pacstrap` no encuentra
            // ninguno de los paquetes `vasak-*` y la instalación muere en el
            // paso del escritorio, después de haber formateado el disco.
            "custom_repositories": [{
                "name": REPO_NOMBRE,
                "url": REPO_URL,
                // Firma obligatoria, y la clave viene de `vasakos-keyring`, que
                // está en la lista de paquetes. `TrustAll` es lo que permite
                // usar la clave del llavero sin que nadie la firme a mano
                // primero: sin eso, la primera instalación no puede validar
                // nada y hay que desactivar la comprobación entera, que es
                // mucho peor.
                "sign_check": "Required",
                "sign_option": "TrustAll",
            }],
            "optional_repositories": [],
        },

        // NetworkManager, que es el que usa el escritorio: `vasak-settings` y el
        // panel hablan con él por D-Bus. Las otras opciones de archinstall
        // (`iwd`, `manual`) dejarían el escritorio sin poder cambiar de red.
        //
        // No es `iso`: copiar la configuración del medio live arrastraría las
        // conexiones que se crearon para instalar, con sus contraseñas, a
        // /etc/NetworkManager del sistema nuevo. Que la red haya que reconectarla
        // una vez es preferible.
        "network_config": { "type": "nm" },

        "packages": paquetes_finales,
        "services": servicios_finales,
        "custom_commands": [],

        // zram y no partición de intercambio. En una máquina con poca memoria
        // rinde más que un swap en disco, y sobre todo no le come disco a la
        // raíz ni obliga a decidir cuánto darle antes de saber cómo se va a usar
        // el equipo.
        "swap": { "enabled": plan.zram, "algorithm": "zstd" },

        "pacman_config": {
            "color": false,
            // Cinco descargas en paralelo. Es el número que usa archinstall y
            // el que trae Arch: subirlo no acelera nada en una conexión normal y
            // vuelve ilegible la salida que parseamos para el progreso.
            "parallel_downloads": 5,
        },

        // Sin perfil de archinstall. Sus perfiles instalan un escritorio de
        // terceros con su greeter y sus drivers, y VasakOS es su propio
        // escritorio: lo que haría un perfil lo hacen `packages` y `services` de
        // acá arriba, más el plugin.
        "profile_config": null,

        // Anotación nuestra, que archinstall ignora. Queda en el archivo que se
        // conserva en el sistema instalado, y es lo que permite saber después
        // con qué firmware se instaló sin tener que deducirlo de las
        // particiones.
        "_vasakos": {
            "firmware": match firmware { Firmware::Uefi => "uefi", Firmware::Bios => "bios" },
            "sistema_archivos": plan.sistema_archivos.como_archinstall(),
            // Queda en el archivo que se conserva en el sistema instalado: es la
            // única forma de saber después qué se eligió al instalar sin
            // deducirlo de la lista de paquetes.
            "complementos": plan.complementos,
        },
    })
}

/// Los grupos del usuario administrador.
///
/// Son los mismos que ponía la configuración de calamares. Cada uno da acceso a
/// una clase de dispositivo, y sacar uno se nota mucho después: sin `video` el
/// brillo no se cambia, sin `storage` no se montan discos externos, sin `uucp`
/// no se abre un puerto serie.
///
/// `systemd-journal` no es un grupo de dispositivo: da lectura (y sólo lectura)
/// del journal de sistema. Es lo que deja a Lince leer el registro del sistema
/// con la habilidad `read_logs` en alcance `system` (vasak-assistant#105); sin
/// él, `journalctl --system` del daemon de usuario no devuelve nada y la
/// habilidad se muestra «no disponible». En Arch `adm` y `wheel` ya reciben esa
/// lectura por la ACL que arma `systemd-tmpfiles`, pero declararlo explícito no
/// depende de esa herencia transitoria y vale igual para el usuario sin `wheel`.
const GRUPOS_ADMIN: &[&str] = &[
    "wheel",
    "adm",
    "audio",
    "video",
    "network",
    "storage",
    "power",
    "lp",
    "optical",
    "scanner",
    "rfkill",
    "uucp",
    "sys",
    "users",
    "systemd-journal",
];

/// Los mismos menos `wheel`: es `wheel` lo que da sudo. `systemd-journal` sí
/// queda: la lectura del journal no es un privilegio de administrador.
const GRUPOS_USUARIO: &[&str] = &[
    "adm",
    "audio",
    "video",
    "network",
    "storage",
    "power",
    "lp",
    "optical",
    "scanner",
    "rfkill",
    "uucp",
    "sys",
    "users",
    "systemd-journal",
];

/// Arma `user_credentials.json`.
///
/// Las contraseñas van **como hash**, no en claro: archinstall acepta las dos
/// formas (`enc_password` y el obsoleto `!password`), y la diferencia es que el
/// archivo en claro queda en el disco del medio live mientras dura la
/// instalación y aparece entero en cualquier volcado de ese archivo.
///
/// El hash lo produce quien llama, con `openssl passwd -6` y la contraseña por
/// entrada estándar. Acá sólo se acomoda.
pub fn credenciales(
    plan: &PlanInstalacion,
    hash_usuario: &str,
    hash_root: Option<&str>,
    frase_cifrado: Option<&str>,
) -> Value {
    let grupos: &[&str] = if plan.administrador {
        GRUPOS_ADMIN
    } else {
        GRUPOS_USUARIO
    };

    let mut creds = json!({
        "users": [{
            "username": plan.usuario,
            "enc_password": hash_usuario,
            "sudo": plan.administrador,
            "groups": grupos,
        }],
    });

    // `null` explícito y no ausente cuando root va deshabilitado: archinstall
    // distingue «no me dieron contraseña de root» de «no hay clave», y con la
    // clave ausente en algunas versiones deja la cuenta con contraseña vacía.
    creds["root_enc_password"] = match hash_root {
        Some(h) => json!(h),
        None => Value::Null,
    };

    if let Some(frase) = frase_cifrado {
        creds["encryption_password"] = json!(frase);
    }

    creds
}

/// El nombre de archivo del plugin, dentro del directorio de datos.
const PLUGIN: &str = "vasakos.py";

/// Dónde está el plugin, con el mismo orden de búsqueda que los paquetes.
pub fn ruta_plugin() -> Option<std::path::PathBuf> {
    let candidatas = [
        std::path::PathBuf::from("src-tauri/plugin").join(PLUGIN),
        std::path::PathBuf::from("plugin").join(PLUGIN),
        Path::new("/usr/share/vasak-installer/plugin").join(PLUGIN),
    ];
    candidatas.into_iter().find(|c| c.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{planificar_borrando, Disco, Firmware};
    use crate::protocol::{EsquemaDisco, Secretos, SistemaArchivos};

    fn disco() -> Disco {
        Disco {
            ruta: "/dev/nvme0n1".into(),
            modelo: "Prueba".into(),
            tamano_bytes: 256 * 1024 * 1024 * 1024,
            sector_logico: 512,
            rotacional: false,
            nvme: true,
            en_uso: false,
            particiones: Vec::new(),
        }
    }

    fn plan(cifrar: bool) -> PlanInstalacion {
        PlanInstalacion {
            disco: "/dev/nvme0n1".into(),
            esquema: EsquemaDisco::BorrarTodo,
            particion_destino: None,
            asignaciones: Vec::new(),
            sistema_archivos: SistemaArchivos::Btrfs,
            cifrar,
            zram: true,
            zona_horaria: "America/Argentina/Buenos_Aires".into(),
            idioma_sistema: "es_AR".into(),
            teclado: "la-latin1".into(),
            ntp: true,
            hostname: "vasak".into(),
            nombre_completo: "Persona de Prueba".into(),
            usuario: "persona".into(),
            administrador: true,
            root_habilitado: false,
            complementos: vec!["firefox".into(), "impresoras".into()],
            secretos: Secretos {
                usuario: "clave-del-usuario".into(),
                root: String::new(),
                cifrado: if cifrar {
                    "frase-del-disco".into()
                } else {
                    String::new()
                },
            },
        }
    }

    fn config(cifrar: bool) -> Value {
        let d = disco();
        let particiones =
            planificar_borrando(&d, Firmware::Uefi, SistemaArchivos::Btrfs, cifrar).unwrap();
        configuracion(
            &plan(cifrar),
            &particiones,
            d.sector_logico,
            Firmware::Uefi,
            &FuentesDePaquetes {
                escritorio: &["base".to_string(), "vasakos-desktop".to_string()],
                aporte: &Aporte {
                    paquetes: vec!["cups".into(), "firefox".into()],
                    servicios: vec!["cups.socket".into()],
                },
                necesarios: &Default::default(),
            },
            Some("4.4.0"),
        )
    }

    #[test]
    fn el_comentario_no_se_cuela_como_paquete() {
        let texto = "\
# un comentario
base
   linux
vasak-desktop # con comentario al final

# otro
zsh";
        assert_eq!(
            leer_paquetes(texto),
            vec!["base", "linux", "vasak-desktop", "zsh"]
        );
    }

    /// Un `#` a mitad de línea comenta el resto. Si no se cortara ahí, el
    /// paquete se llamaría `vasak-desktop # con comentario` y `pacstrap`
    /// fallaría con «target not found» nombrando toda la línea.
    #[test]
    fn el_archivo_real_de_paquetes_parsea() {
        let contenido = include_str!("../paquetes.txt");
        let paquetes = leer_paquetes(contenido);

        // Ninguno con espacios ni con `#`: eso sería el parseo dejando pasar
        // basura que pacman rechaza. Importa más que antes, porque ahora el
        // archivo es casi todo comentario.
        for p in &paquetes {
            assert!(!p.contains(' '), "«{p}» tiene un espacio");
            assert!(!p.contains('#'), "«{p}» tiene un numeral");
        }
        // Lo que no puede faltar. `vasakos-desktop` es el escritorio entero:
        // arrastra por dependencia `vasak-desktop`, `vasak-session-manager`,
        // `greetd`, `wayfire`, `networkmanager` y los llaveros, que es lo que
        // esta prueba enumeraba de a uno cuando la lista estaba escrita acá. Sin
        // él la instalación termina en una consola de texto.
        //
        // Que ese metapaquete tenga las dependencias correctas es asunto de su
        // PKGBUILD, que vive en otro repositorio: nombrarlas de nuevo desde acá
        // sería reinventar las dos fuentes de verdad que el metapaquete vino a
        // eliminar.
        for imprescindible in ["vasakos-desktop", "linux", "linux-headers", "noto-fonts"] {
            assert!(
                paquetes.iter().any(|p| p == imprescindible),
                "falta {imprescindible} en paquetes.txt"
            );
        }
        // Y lo que no puede estar: lo que sólo sirve en el medio live, que se
        // queda en `packages.x86_64`. El instalador anterior se removía a sí
        // mismo del sistema instalado, y calamares no tiene por qué viajar.
        for sobra in [
            "vasakos-calamares",
            "vasakos-calamares-config",
            "mkinitcpio-archiso",
            "vasak-installer",
            "archinstall",
            "memtest86+",
            "syslinux",
        ] {
            assert!(
                !paquetes.iter().any(|p| p == sobra),
                "{sobra} no tendría que estar en el sistema instalado"
            );
        }
        // El archivo se redujo al metapaquete más un puñado de agregados
        // puntuales (el kernel, las fuentes de fuera de la ISO y los tres
        // paquetes de Limine): si vuelve a tener decenas de entradas es que
        // alguien copió la lista de la ISO de vuelta acá, que es exactamente la
        // divergencia que se sacó de encima.
        assert!(
            paquetes.len() < 15,
            "salieron {} paquetes; el escritorio va en las depends de              vasakos-desktop, no acá",
            paquetes.len()
        );
    }

    /// Lo que mató la instalación en BIOS: una partición con `fs_type` en `null`.
    ///
    /// `_setup_partition` de archinstall pide `safe_fs_type` para **todas** las
    /// que crea, y esa propiedad lanza `ValueError('File system type is not set')`
    /// si el valor no está. Pasaba con la `bios_grub`, que ya no se arma, pero la
    /// prueba mira el JSON —que es lo que archinstall lee— y no el plan.
    #[test]
    fn ninguna_particion_del_json_va_sin_fs_type() {
        let d = disco();
        for firmware in [Firmware::Uefi, Firmware::Bios] {
            for fs in [SistemaArchivos::Ext4, SistemaArchivos::Btrfs] {
                let particiones = planificar_borrando(&d, firmware, fs, false).unwrap();
                let c = configuracion(
                    &plan(false),
                    &particiones,
                    d.sector_logico,
                    firmware,
                    &FuentesDePaquetes {
                        escritorio: &["base".to_string()],
                        aporte: &Aporte::default(),
                        necesarios: &Default::default(),
                    },
                    Some("4.4.0"),
                );
                let del_json = c["disk_config"]["device_modifications"][0]["partitions"]
                    .as_array()
                    .expect("hay particiones");
                assert!(!del_json.is_empty());
                for p in del_json {
                    assert!(
                        p["fs_type"].is_string(),
                        "fs_type = {} con {firmware:?}/{fs:?}",
                        p["fs_type"]
                    );
                }
            }
        }
    }

    /// **El JSON tiene que llevar una partición que archinstall reconozca como
    /// arranque, en los dos firmwares.**
    ///
    /// Es el mismo control que en `layout`, pero sobre lo que de verdad se le
    /// entrega a archinstall: entre el plan y el JSON hay una traducción, y un
    /// error ahí da el mismo `Could not detect boot at mountpoint /mnt` con el
    /// plan perfectamente bien.
    #[test]
    fn el_json_siempre_lleva_una_particion_de_arranque() {
        for firmware in [Firmware::Uefi, Firmware::Bios] {
            for fs in [SistemaArchivos::Ext4, SistemaArchivos::Btrfs] {
                let d = disco();
                let particiones = planificar_borrando(&d, firmware, fs, false).unwrap();
                let c = configuracion(
                    &plan(false),
                    &particiones,
                    d.sector_logico,
                    firmware,
                    &FuentesDePaquetes {
                        escritorio: &["base".to_string()],
                        aporte: &Aporte::default(),
                        necesarios: &Default::default(),
                    },
                    Some("4.4.0"),
                );
                let del_json = c["disk_config"]["device_modifications"][0]["partitions"]
                    .as_array()
                    .unwrap();

                // Lo que hace `get_boot_partition`: bandera `boot` y punto de
                // montaje, las dos cosas en la misma partición.
                let arranque = del_json
                    .iter()
                    .find(|p| {
                        let con_bandera = p["flags"]
                            .as_array()
                            .map(|f| f.iter().any(|x| x == "boot"))
                            .unwrap_or(false);
                        con_bandera && !p["mountpoint"].is_null()
                    })
                    .unwrap_or_else(|| {
                        panic!("{firmware:?}/{fs:?}: el JSON no lleva partición de arranque: {del_json:#?}")
                    });

                assert_eq!(arranque["mountpoint"], "/boot", "{firmware:?}/{fs:?}");
                assert!(
                    !arranque["fs_type"].is_null(),
                    "{firmware:?}/{fs:?}: sin fs_type archinstall muere en safe_fs_type"
                );
            }
        }
    }

    /// El cargador es Limine, con la `L` en mayúscula que archinstall espera,
    /// y las instantáneas siguen pidiéndose a snapper. Con GRUB no hay menú de
    /// instantáneas arrancables.
    #[test]
    fn el_json_pide_limine_y_no_grub() {
        let c = config(false);
        assert_eq!(c["bootloader_config"]["bootloader"], "Limine");
        assert_eq!(c["bootloader_config"]["uki"], false);
        assert_eq!(
            c["disk_config"]["btrfs_options"]["snapshot_config"]["type"],
            "Snapper"
        );
    }

    /// Los paquetes que arman el menú de instantáneas tienen que viajar en la
    /// base, o el plugin configura algo que no está instalado.
    #[test]
    fn la_base_trae_los_paquetes_de_limine() {
        let paquetes = leer_paquetes(include_str!("../paquetes.txt"));
        for p in ["limine", "limine-mkinitcpio-hook", "limine-snapper-sync"] {
            assert!(paquetes.iter().any(|x| x == p), "falta {p} en paquetes.txt");
        }
    }

    #[test]
    fn en_bios_el_json_no_marca_ninguna_esp() {
        // `esp` en un disco que arranca por BIOS marca una partición de sistema
        // EFI que nadie va a leer.
        let d = disco();
        let particiones =
            planificar_borrando(&d, Firmware::Bios, SistemaArchivos::Btrfs, false).unwrap();
        let c = configuracion(
            &plan(false),
            &particiones,
            d.sector_logico,
            Firmware::Bios,
            &FuentesDePaquetes {
                escritorio: &["base".to_string()],
                aporte: &Aporte::default(),
                necesarios: &Default::default(),
            },
            Some("4.4.0"),
        );
        let del_json = c["disk_config"]["device_modifications"][0]["partitions"]
            .as_array()
            .unwrap();

        for p in del_json {
            if let Some(banderas) = p["flags"].as_array() {
                assert!(
                    !banderas.iter().any(|x| x == "esp"),
                    "en BIOS quedó una bandera esp: {p:#?}"
                );
            }
        }
    }

    #[test]
    fn el_repositorio_de_vasakos_va_en_la_configuracion() {
        let c = config(false);
        let repos = &c["mirror_config"]["custom_repositories"];
        assert_eq!(repos[0]["name"], REPO_NOMBRE);
        assert_eq!(repos[0]["sign_check"], "Required");
        // Sin el repo, `pacstrap` no encuentra ningún `vasak-*` y la
        // instalación muere **después** de formatear el disco.
        assert!(repos[0]["url"].as_str().unwrap().contains("$repo"));
    }

    /// La URL tiene el orden de componentes de VasakOS y no el de Arch.
    ///
    /// Arch sirve `$repo/os/$arch`; VasakOS sirve `repo/$arch/$repo`. Escribir
    /// el de Arch —que es el que uno recuerda— produce un 404 en cada paquete
    /// `vasak-*`, y eso se descubre a los veinte minutos de instalación, con el
    /// disco ya formateado. El test fija el orden exacto.
    #[test]
    fn la_url_del_repositorio_tiene_el_orden_de_vasakos() {
        assert_eq!(REPO_URL, "https://repo.vasak.net.ar/repo/$arch/$repo");
        // El error concreto que se cometió: la convención de Arch.
        assert!(
            !REPO_URL.contains("/os/"),
            "«/os/» es la convención de Arch, no la de VasakOS"
        );
        // `$arch` va antes que `$repo`.
        let arch = REPO_URL.find("$arch").expect("falta $arch");
        let repo = REPO_URL.rfind("$repo").expect("falta $repo");
        assert!(
            arch < repo,
            "$arch tiene que ir antes que $repo: {REPO_URL}"
        );
    }

    /// **Las instantáneas se piden en el JSON, y sólo con btrfs.**
    ///
    /// `setup_btrfs_snapshot` de archinstall es lo que instala snapper y
    /// `grub-btrfs` —el que pone las instantáneas en el menú de arranque—, y
    /// no corre si esta clave no está. El nombre del tipo va tal cual: es un
    /// `StrEnum` de Python y `SnapshotType("snapper")` en minúscula revienta.
    ///
    /// La condición tiene que ser la misma que la de archinstall
    /// (`has_default_btrfs_vols`: un subvolumen `@` montado en `/`). Con ext4 o
    /// xfs no hay subvolúmenes y la clave no debe aparecer, porque diría que va
    /// a pasar algo que no va a pasar.
    #[test]
    fn las_instantaneas_se_piden_solo_cuando_hay_btrfs() {
        let c = config(false);
        assert_eq!(
            c["disk_config"]["btrfs_options"]["snapshot_config"]["type"], "Snapper",
            "{}",
            c["disk_config"]
        );

        for fs in [SistemaArchivos::Ext4, SistemaArchivos::Xfs] {
            let d = disco();
            let particiones = planificar_borrando(&d, Firmware::Uefi, fs, false).unwrap();
            // Sin subvolumen `@`, archinstall ignoraría la clave: que no esté.
            assert!(
                !particiones
                    .particiones
                    .iter()
                    .any(|p| p.subvolumenes.iter().any(|(n, _)| *n == "@")),
                "{fs:?}: apareció un subvolumen @ donde no debería haberlo"
            );
            let c = configuracion(
                &plan(false),
                &particiones,
                d.sector_logico,
                Firmware::Uefi,
                &FuentesDePaquetes {
                    escritorio: &["base".to_string()],
                    aporte: &Default::default(),
                    necesarios: &Default::default(),
                },
                Some("4.4.0"),
            );
            assert!(
                c["disk_config"]["btrfs_options"].is_null(),
                "{fs:?}: {}",
                c["disk_config"]
            );
        }
    }

    #[test]
    fn la_raiz_btrfs_va_sin_punto_de_montaje_y_con_subvolumenes() {
        let c = config(false);
        let particiones = c["disk_config"]["device_modifications"][0]["partitions"]
            .as_array()
            .unwrap();
        assert_eq!(particiones.len(), 2);

        let esp = &particiones[0];
        assert_eq!(esp["mountpoint"], "/boot");
        assert_eq!(esp["fs_type"], "fat32");

        let raiz = &particiones[1];
        assert!(raiz["mountpoint"].is_null(), "{raiz}");
        assert_eq!(raiz["btrfs"].as_array().unwrap().len(), 7);
        assert_eq!(raiz["btrfs"][0]["name"], "@");
        assert_eq!(raiz["btrfs"][0]["mountpoint"], "/");
    }

    #[test]
    fn los_tamanos_llevan_el_sector_del_disco() {
        let mut d = disco();
        d.sector_logico = 4096; // un disco 4Kn
        let particiones =
            planificar_borrando(&d, Firmware::Uefi, SistemaArchivos::Ext4, false).unwrap();
        let c = configuracion(
            &plan(false),
            &particiones,
            d.sector_logico,
            Firmware::Uefi,
            &FuentesDePaquetes {
                escritorio: &[],
                aporte: &Aporte::default(),
                necesarios: &Default::default(),
            },
            None,
        );
        let esp = &c["disk_config"]["device_modifications"][0]["partitions"][0];
        // Con 512 fijo, archinstall calcularía ocho veces menos espacio del que
        // hay y la última partición no entraría.
        assert_eq!(esp["size"]["sector_size"]["value"], 4096);
        assert_eq!(esp["start"]["sector_size"]["value"], 4096);
        assert_eq!(esp["size"]["unit"], "MiB");
    }

    #[test]
    fn sin_cifrado_no_aparece_la_seccion_de_cifrado() {
        let c = config(false);
        assert!(c["disk_config"].get("disk_encryption").is_none(), "{c}");
    }

    #[test]
    fn con_cifrado_se_apunta_a_la_raiz_y_no_al_esp() {
        let c = config(true);
        let cifrado = &c["disk_config"]["disk_encryption"];
        assert_eq!(cifrado["encryption_type"], "luks");
        let ids = cifrado["partitions"].as_array().unwrap();
        // Sólo una, y es la segunda: cifrar el ESP produce un equipo que no
        // arranca porque el firmware lo lee antes de que exista quien descifre.
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0], "vsk-part-1");
    }

    #[test]
    fn el_json_no_lleva_ninguna_contrasena() {
        let c = config(true);
        let texto = c.to_string();
        // La configuración se conserva en el sistema instalado. Una contraseña
        // acá quedaría en el disco para siempre.
        assert!(!texto.contains("clave-del-usuario"), "{texto}");
        assert!(!texto.contains("frase-del-disco"), "{texto}");
    }

    #[test]
    fn las_credenciales_llevan_el_hash_y_no_la_contrasena() {
        let p = plan(true);
        let creds = credenciales(&p, "$6$sal$hash", None, Some("frase-del-disco"));
        let texto = creds.to_string();

        assert!(!texto.contains("clave-del-usuario"), "{texto}");
        assert_eq!(creds["users"][0]["enc_password"], "$6$sal$hash");
        assert_eq!(creds["users"][0]["username"], "persona");
        assert_eq!(creds["users"][0]["sudo"], true);
        // La frase de LUKS sí va en claro: cryptsetup necesita la frase, no un
        // hash. Por eso este archivo se borra al terminar.
        assert_eq!(creds["encryption_password"], "frase-del-disco");
    }

    #[test]
    fn root_deshabilitado_deja_la_clave_en_null_explicito() {
        let creds = credenciales(&plan(false), "$6$x$y", None, None);
        // Presente y `null`, no ausente: con la clave ausente algunas versiones
        // de archinstall dejan root con contraseña vacía, que es peor que
        // bloqueada.
        assert!(creds.get("root_enc_password").is_some());
        assert!(creds["root_enc_password"].is_null());
    }

    #[test]
    fn un_usuario_sin_privilegios_no_va_a_wheel() {
        let mut p = plan(false);
        p.administrador = false;
        let creds = credenciales(&p, "$6$x$y", None, None);
        let grupos: Vec<String> = creds["users"][0]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g.as_str().unwrap().to_string())
            .collect();
        assert!(!grupos.contains(&"wheel".to_string()), "{grupos:?}");
        assert_eq!(creds["users"][0]["sudo"], false);
        // Pero sí a los de dispositivos: sin `video` no puede cambiar el brillo
        // de su propia pantalla.
        assert!(grupos.contains(&"video".to_string()));
        assert!(grupos.contains(&"audio".to_string()));
    }

    /// Lince lee el journal de sistema (`journalctl --system`) y eso lo da la
    /// pertenencia a `systemd-journal`: tiene que estar en los dos tipos de
    /// usuario, y sin sumar `wheel` al que no es administrador.
    #[test]
    fn el_usuario_queda_en_systemd_journal_para_leer_el_journal() {
        for administrador in [true, false] {
            let mut p = plan(false);
            p.administrador = administrador;
            let creds = credenciales(&p, "$6$x$y", None, None);
            let grupos: Vec<&str> = creds["users"][0]["groups"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g.as_str().unwrap())
                .collect();
            assert!(
                grupos.contains(&"systemd-journal"),
                "administrador={administrador}: {grupos:?}"
            );
            assert_eq!(
                grupos.contains(&"wheel"),
                administrador,
                "administrador={administrador}: {grupos:?}"
            );
        }
    }

    /// Los paquetes de los complementos se suman a los del escritorio.
    #[test]
    fn los_complementos_se_funden_en_la_lista_de_paquetes() {
        let c = config(false);
        let paquetes: Vec<&str> = c["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();

        assert!(paquetes.contains(&"vasakos-desktop"), "{paquetes:?}");
        assert!(paquetes.contains(&"firefox"), "{paquetes:?}");
        assert!(paquetes.contains(&"cups"), "{paquetes:?}");

        // Ordenados y sin repetidos: dos instalaciones con la misma elección
        // tienen que producir el mismo archivo para poder compararlos.
        let mut ordenados = paquetes.clone();
        ordenados.sort_unstable();
        assert_eq!(paquetes, ordenados, "los paquetes no salen ordenados");
        ordenados.dedup();
        assert_eq!(paquetes.len(), ordenados.len(), "hay paquetes repetidos");
    }

    /// Los servicios de un complemento se suman a los fijos, sin pisarlos.
    ///
    /// `greetd` es el único del que depende que la instalación parezca haber
    /// funcionado: si la fusión lo reemplazara en vez de sumarse, el equipo
    /// arrancaría a una consola de texto.
    #[test]
    fn los_servicios_de_los_complementos_no_pisan_los_del_sistema() {
        let c = config(false);
        let servicios: Vec<&str> = c["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();

        assert!(servicios.contains(&"greetd"), "{servicios:?}");
        assert!(servicios.contains(&"NetworkManager"), "{servicios:?}");
        assert!(servicios.contains(&"cups.socket"), "{servicios:?}");
    }

    /// Sin complementos, la configuración es la de antes de que existieran.
    #[test]
    fn sin_complementos_no_se_suma_nada() {
        let d = disco();
        let particiones =
            planificar_borrando(&d, Firmware::Uefi, SistemaArchivos::Btrfs, false).unwrap();
        let mut p = plan(false);
        p.complementos.clear();
        let c = configuracion(
            &p,
            &particiones,
            d.sector_logico,
            Firmware::Uefi,
            &FuentesDePaquetes {
                escritorio: &["base".to_string()],
                aporte: &Aporte::default(),
                necesarios: &Default::default(),
            },
            None,
        );
        assert_eq!(c["packages"].as_array().unwrap().len(), 1);
        assert_eq!(
            c["services"].as_array().unwrap().len(),
            SERVICIOS.len(),
            "sin complementos los servicios son sólo los fijos"
        );
    }

    /// Sin `systemd-resolved` habilitado, una VPN se conecta y no cambia el DNS.
    ///
    /// El escritorio instala `systemd-resolvconf`, que es el puente para que algo
    /// que llame a `resolvconf` —openvpn, vpnc, el plugin de NetworkManager— le
    /// hable a `systemd-resolved`. Si el servicio no queda habilitado, ese puente
    /// no lleva a ninguna parte: el `resolvconf` que se ejecuta no tiene con quién
    /// hablar, y los nombres de la red remota no resuelven.
    #[test]
    fn systemd_resolved_queda_habilitado() {
        let c = config(false);
        let servicios: Vec<&str> = c["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        assert!(servicios.contains(&"systemd-resolved"), "{servicios:?}");
    }

    /// Los proveedores de dependencias virtuales van nombrados, no elegidos.
    ///
    /// pacman resuelve una dependencia virtual buscando primero entre los
    /// paquetes pedidos **como objetivo**; las dependencias de un objetivo no
    /// cuentan, así que estar dentro de `vasakos-desktop` no alcanza. Cuando
    /// ninguno es objetivo elige por orden de repositorio y después alfabético,
    /// y eso ya rompió una instalación: para `jack` eligió `jack2`, que
    /// conflictúa con `pipewire-jack`, y pacstrap murió con «unresolvable
    /// package conflicts» con el disco ya formateado.
    #[test]
    fn los_proveedores_virtuales_van_como_paquetes_pedidos() {
        let paquetes = leer_paquetes(include_str!("../paquetes.txt"));
        for (proveedor, virtual_) in [
            ("pipewire-jack", "jack"),
            ("mkinitcpio", "initramfs"),
            ("mesa", "opengl-driver"),
            ("noto-fonts", "ttf-font"),
        ] {
            assert!(
                paquetes.iter().any(|p| p == proveedor),
                "sin «{proveedor}» pedido, pacman elige solo quién provee «{virtual_}»"
            );
        }
    }

    /// La fuente de base se nombra como objetivo, y por eso deja de elegirla pacman.
    ///
    /// `ttf-font` es una dependencia virtual —la tiene Firefox— con once
    /// proveedores. pacman la satisface buscando primero entre los paquetes que
    /// se le pidieron **como objetivo**; las dependencias de un objetivo no
    /// cuentan, así que `noto-fonts` metido dentro de `vasakos-desktop` no
    /// alcanzaba y pacman elegía solo: en una raíz vacía instalaba
    /// `gnu-free-fonts`, que no eligió nadie.
    #[test]
    fn la_fuente_de_base_va_como_paquete_pedido() {
        let paquetes = leer_paquetes(include_str!("../paquetes.txt"));
        assert!(
            paquetes.iter().any(|p| p == "noto-fonts"),
            "sin esto, la fuente que satisface `ttf-font` la elige pacman: {paquetes:?}"
        );
    }

    #[test]
    fn no_hay_perfil_de_archinstall() {
        // Un perfil instalaría un escritorio de terceros con su propio greeter,
        // que competiría con greetd por el arranque gráfico.
        assert!(config(false)["profile_config"].is_null());
    }

    #[test]
    fn greetd_esta_entre_los_servicios() {
        let c = config(false);
        let servicios: Vec<&str> = c["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        // Es el único servicio del que depende que la instalación *parezca*
        // haber funcionado: sin él el equipo arranca a una consola de texto.
        assert!(servicios.contains(&"greetd"), "{servicios:?}");
        assert!(servicios.contains(&"NetworkManager"), "{servicios:?}");
    }

    #[test]
    fn el_bluetooth_se_habilita_siempre_aunque_no_haya_hardware_ni_complementos() {
        // La decisión de producto es que el Bluetooth venga de fábrica: su unidad
        // tiene que salir habilitada en el JSON que recibe archinstall en **toda**
        // instalación, sin depender de que la máquina tenga un adaptador ni de que
        // el usuario haya elegido ningún complemento. Por eso se arma el caso más
        // pelado posible —`aporte` vacío y `necesarios` por defecto, es decir
        // ningún servicio detectado por hardware— y aun así `bluetooth` tiene que
        // estar en `services`.
        //
        // Sin el arreglo (bluetooth fuera de `SERVICIOS` y aportado sólo por el
        // hardware) este caso no lo incluye, que es exactamente la regresión que
        // dejaba un equipo recién instalado sin Bluetooth.
        let d = disco();
        let particiones =
            planificar_borrando(&d, Firmware::Uefi, SistemaArchivos::Btrfs, false).unwrap();
        let mut p = plan(false);
        p.complementos.clear();
        let c = configuracion(
            &p,
            &particiones,
            d.sector_logico,
            Firmware::Uefi,
            &FuentesDePaquetes {
                escritorio: &["base".to_string(), "vasakos-desktop".to_string()],
                aporte: &Aporte::default(),
                necesarios: &Default::default(),
            },
            Some("4.4.0"),
        );
        let servicios: Vec<&str> = c["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        assert!(
            servicios.contains(&"bluetooth"),
            "el Bluetooth tiene que venir habilitado de fábrica: {servicios:?}"
        );
    }

    #[test]
    fn la_lista_fija_no_habilita_servicios_de_paquetes_condicionales() {
        // Un servicio de esta lista se habilita en **toda** instalación, y
        // `enable_service` de archinstall lanza `ServiceException` si la unidad
        // no existe: la instalación aborta con el disco ya formateado.
        //
        // O sea que acá sólo pueden estar los servicios de paquetes que el
        // escritorio instala siempre. Estos tres no lo son —vienen del hardware
        // detectado o de un complemento—, así que no pueden estar fijos.
        for condicional in ["ModemManager", "smartd", "cups"] {
            assert!(
                !SERVICIOS.contains(&condicional),
                "{condicional} se habilitaría sin garantía de que su paquete esté instalado"
            );
        }
        // `bluetooth`, en cambio, **sí** va fijo: su paquete `bluez` lo arrastra
        // siempre el metapaquete `vasakos-desktop`, así que la unidad existe en
        // toda instalación. Estuvo fuera de la lista mientras bluez dependía de
        // detectar un adaptador; volverlo incondicional es lo que lo habilita acá.
        assert!(
            SERVICIOS.contains(&"bluetooth"),
            "con bluez incondicional en el metapaquete, bluetooth va de fábrica"
        );
    }

    #[test]
    fn cada_servicio_fijo_tiene_quien_lo_traiga() {
        // El otro lado de la regla: la lista no puede crecer sin decir de dónde
        // sale cada unidad. Los `systemd-*` los trae systemd, que está siempre, y
        // `bluetooth` lo trae `bluez`, que arrastra el metapaquete del escritorio.
        let duenos = [
            "greetd",
            "NetworkManager",
            "bluetooth",
            "systemd-timesyncd",
            "avahi-daemon",
            "systemd-resolved",
        ];

        for servicio in SERVICIOS {
            assert!(
                duenos.contains(servicio),
                "servicio sin dueño documentado: {servicio}"
            );
        }
    }

    #[test]
    fn un_sistema_en_japones_lleva_sus_fuentes() {
        // Sin esto, alguien que elige japonés instala un sistema que muestra
        // cuadraditos en su propio menú. Arranca perfecto y no se puede leer.
        assert_eq!(paquetes_del_idioma("ja_JP.UTF-8"), Some("noto-fonts-cjk"));
        assert_eq!(paquetes_del_idioma("ko_KR"), Some("noto-fonts-cjk"));
    }

    #[test]
    fn las_variantes_de_chino_cuentan_todas() {
        // El catálogo tiene zh_CN, zh_TW, zh_HK y más: lo que decide es la
        // lengua y no el país, así que se compara el prefijo.
        for idioma in ["zh_CN.UTF-8", "zh_TW", "zh_HK.UTF-8", "zh_SG"] {
            assert_eq!(
                paquetes_del_idioma(idioma),
                Some("noto-fonts-cjk"),
                "{idioma}"
            );
        }
    }

    #[test]
    fn un_sistema_en_espanol_no_carga_299_mib_por_si_acaso() {
        // Que es lo que hacía el metapaquete.
        for idioma in [
            "es_AR.UTF-8",
            "en_US.UTF-8",
            "pt_BR",
            "de_DE.UTF-8",
            "ar_EG",
        ] {
            assert_eq!(paquetes_del_idioma(idioma), None, "{idioma}");
        }
    }

    #[test]
    fn un_idioma_vacio_no_agrega_nada() {
        assert_eq!(paquetes_del_idioma(""), None);
    }

    #[test]
    fn lo_necesario_entra_en_la_lista_de_paquetes() {
        // Lo del hardware y lo del idioma van en la misma lista que el
        // escritorio, no entre los complementos: un fallo instalándolos tiene
        // que hacer fallar la instalación.
        let necesarios = crate::hardware::Necesarios {
            paquetes: ["sof-firmware".to_string(), "noto-fonts-cjk".to_string()]
                .into_iter()
                .collect(),
            servicios: Default::default(),
        };
        let lista = paquetes_finales(&FuentesDePaquetes {
            escritorio: &["vasakos-desktop".to_string()],
            aporte: &Aporte::default(),
            necesarios: &necesarios,
        });

        assert!(lista.contains(&"sof-firmware".to_string()));
        assert!(lista.contains(&"noto-fonts-cjk".to_string()));
        assert!(lista.contains(&"vasakos-desktop".to_string()));
    }
}
