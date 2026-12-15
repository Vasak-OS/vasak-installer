//! Prueba de integración de la compuerta de espejos con `pacman` de verdad.
//!
//! Vive en `tests/` —y no en el módulo de `conflictos`— porque necesita pacman
//! instalado y privilegios de root: es integración, no unidad. La lógica
//! (interpretar el resultado, cancelar, armar el comando) ya la cubren las
//! pruebas herméticas de `conflictos`. Acá se comprueba lo único que ésas no
//! pueden: que `pacman -Sy` contra un espejo caído de verdad frena con un error,
//! que es el bug que originó la compuerta.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

use vasak_installer_lib::conflictos::{espejos_alcanzables, Vigilancia};

/// Un `pacman.conf` con un único repositorio cuyo espejo rechaza la conexión al
/// instante: el puerto 9 (descarte) de la propia máquina, sin red real. Así un
/// espejo caído se reproduce igual en cualquier lado.
fn config_con_espejo_muerto(dir: &Path) -> PathBuf {
    let config = dir.join("pacman.conf");
    let contenido = format!(
        "[options]\nArchitecture = auto\nDBPath = {}\n\n[core]\nServer = http://127.0.0.1:9/$repo\n",
        dir.join("dbpath-ignorado").display()
    );
    std::fs::write(&config, contenido).expect("escribir el pacman.conf de prueba");
    config
}

/// El cuerpo de la prueba del espejo caído; sólo corre como root, igual que el
/// helper en producción (`pacman -Sy` se niega a sincronizar sin serlo).
fn comprobar_espejo_muerto() {
    let dir = std::env::temp_dir().join(format!("vasak-espejo-muerto-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("crear el directorio de prueba");
    let config = config_con_espejo_muerto(&dir);

    let cancelado = AtomicBool::new(false);
    let grupo = AtomicI32::new(0);
    let v = Vigilancia {
        plazo: Duration::from_secs(30),
        cancelado: &cancelado,
        grupo: &grupo,
    };
    let resultado = espejos_alcanzables(&dir, Some(&config), &v);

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
    // Es el bug: con el espejo caído `revisar` caía a la base vieja de la ISO y
    // pasaba, se formateaba el disco y recién ahí moría `pacstrap`.
    //
    // `pacman -Sy` exige ser root. Como root se corre directo; si no, la prueba
    // se relanza a sí misma en un espacio de nombres de usuario (`unshare -r`),
    // donde es root sin serlo en el sistema. Si el entorno no lo permite, se
    // avisa y no se prueba: nunca pasa en falso.
    //
    // Tampoco corre sin `pacman` (Debian, Fedora): daría el error de spawn y la
    // aserción del espejo fallaría sin ser un bug.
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
            "un_espejo_caido_frena_la_comprobacion_de_espejos",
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
