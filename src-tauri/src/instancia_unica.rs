//! Una sola ventana del instalador, siempre.
//!
//! Volver a lanzar el instalador estando ya abierto levanta otro proceso
//! entero: otro backend de Rust, otro WebKit de ~150 MB y otra copia de la misma
//! pantalla. Y acá pesa más que en cualquier otra aplicación, porque el segundo
//! backend también vuelve a abrir el canal privilegiado con el ayudante que
//! corre como root (ver `sidecar.rs`): dos backends hablándole al mismo disco a
//! la vez es exactamente lo que no queremos. La segunda invocación tiene que
//! traer al frente la ventana que ya está y salir.
//!
//! La atiende la clausura del plugin `single-instance` (ver `lib.rs`), que corre
//! **dentro del proceso vivo** y llama a [`traer_al_frente`]. No se rutea ningún
//! argumento: el instalador no abre nada por línea de órdenes, así que alcanza
//! con el foco a la ventana existente.
//!
//! ── Por qué va en su propio archivo ─────────────────────────────────────────
//!
//! El trabajo de verdad es glue del escritorio: traer la ventana al frente y un
//! pedido de D-Bus. Nada de eso corre en una prueba —hace falta un compositor y
//! un bus de sesión—, así que forzar una prueba de integración para subir la
//! cobertura sería frágil. En su lugar este módulo queda **excluido de la
//! cobertura** en el CI compartido (precedente Vasak-OS/.github#61, igual que
//! `vasak-gallery` y `vasak-monitor`), y lo que **sí** es probable —el armado
//! del mensaje de D-Bus— se separa en [`present_app_message`] y se prueba.

use tauri::{AppHandle, Manager, Runtime};

/// La etiqueta de la única ventana, la que Tauri le pone a una declarada sin
/// `label`. Es la misma que nombra `capabilities/default.json`.
const VENTANA: &str = "main";

/// Cómo nombra el compositor a esta ventana: el pedido al escritorio lo lleva
/// para que sepa a cuál traer al frente.
const APP_ID: &str = "vasak-installer";

/// Trae al frente la ventana que ya existe.
///
/// Los tres pasos locales no son el mismo: la ventana puede estar **minimizada**
/// o simplemente detrás. Con `show()` solo, una minimizada sigue minimizada.
/// Cada uno va por separado y ninguno frena al siguiente.
pub fn traer_al_frente<R: Runtime>(app: &AppHandle<R>) {
    let Some(ventana) = app.get_webview_window(VENTANA) else {
        // No hay ventana que traer. Pasa si se cerró; no hay nada que hacer, y
        // desde luego no abrir una nueva sin que nadie la haya pedido.
        return;
    };

    // `set_focus` se llama igual aunque en Wayland no alcance (ver
    // `pedir_al_frente`): en otros compositores sí funciona y no cuesta nada.
    let _ = ventana.unminimize();
    let _ = ventana.show();
    let _ = ventana.set_focus();

    // Lo que hace el trabajo de verdad en Wayland: el pedido al escritorio.
    tauri::async_runtime::spawn(pedir_al_frente());
}

/// Le pide al escritorio que traiga esta ventana al frente.
///
/// En Wayland una aplicación **no puede** traerse sola al frente: es a
/// propósito, para que ninguna te robe el foco. `set_focus()` termina en un
/// `present()` de GTK que el compositor ignora sin un token de activación, y una
/// segunda invocación lanzada desde una terminal no tiene ninguno que pasar.
///
/// El único que puede es el compositor, y de todo el escritorio el único que le
/// habla es vasak-desktop. Así que se le pide a él, por `PresentApp`. Es el mismo
/// mensaje que usan `vasak-settings` y `vasak-text`.
///
/// Va **sin esperar respuesta**: ese servicio no contesta ninguno de sus
/// métodos, y una llamada normal se quedaría colgada hasta que venciera el plazo
/// de D-Bus. Si el escritorio no está corriendo, no pasa nada: la ventana ya se
/// mostró, sólo que puede quedar detrás.
async fn pedir_al_frente() {
    let conexion = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[instancia-única] sin bus de sesión para pedir el frente: {e}");
            return;
        }
    };

    match present_app_message() {
        Ok(mensaje) => {
            if let Err(e) = conexion.send(&mensaje).await {
                eprintln!("[instancia-única] no se pudo pedir traer la ventana al frente: {e}");
            }
        }
        Err(e) => eprintln!("[instancia-única] no se pudo armar el pedido de traer al frente: {e}"),
    }
}

/// El pedido `PresentApp` al escritorio, sin mandarlo: separado para poder probar
/// que va sin esperar respuesta y sin arrancar el escritorio.
fn present_app_message() -> zbus::Result<zbus::message::Message> {
    zbus::message::Message::method_call("/org/vasak/os/Desktop", "PresentApp")
        .and_then(|b| b.destination("org.vasak.os.Desktop"))
        .and_then(|b| b.interface("org.vasak.os.Desktop"))
        .and_then(|b| b.with_flags(zbus::message::Flags::NoReplyExpected))
        // Y sin arrancar el escritorio si no está: volver a lanzar el instalador
        // no tiene por qué encenderlo. `NoReplyExpected` no evita esa
        // activación, hace falta decirlo aparte.
        .and_then(|b| b.with_flags(zbus::message::Flags::NoAutoStart))
        .and_then(|b| b.build(&(APP_ID,)))
}

#[cfg(test)]
mod tests {
    use zbus::message::Flags;

    use super::{present_app_message, APP_ID};

    #[test]
    fn el_pedido_al_frente_va_al_escritorio_sin_respuesta_ni_arranque() {
        let mensaje = present_app_message().expect("el pedido se arma");
        let cabecera = mensaje.header();
        assert_eq!(
            cabecera.destination().map(|d| d.as_str()),
            Some("org.vasak.os.Desktop")
        );
        assert_eq!(
            cabecera.interface().map(|i| i.as_str()),
            Some("org.vasak.os.Desktop")
        );
        assert_eq!(cabecera.member().map(|m| m.as_str()), Some("PresentApp"));
        assert_eq!(
            cabecera.path().map(|p| p.as_str()),
            Some("/org/vasak/os/Desktop")
        );
        let banderas = cabecera.primary().flags();
        assert!(
            banderas.contains(Flags::NoReplyExpected),
            "no espera respuesta"
        );
        assert!(
            banderas.contains(Flags::NoAutoStart),
            "no arranca el escritorio"
        );
        let (id,): (String,) = mensaje.body().deserialize().expect("cuerpo (s)");
        assert_eq!(id, APP_ID);
        assert_eq!(id, "vasak-installer");
    }
}
