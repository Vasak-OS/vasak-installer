"""Plugin de archinstall para VasakOS.

Hace dos cosas, y la elección de hacerlas acá es deliberada:

1. **Emite progreso legible por máquina.** archinstall sólo escribe texto para
   humanos, así que sin esto la barra de la interfaz tendría que salir de
   adivinar la redacción de sus mensajes — y cualquier cambio de una palabra en
   archinstall dejaría la barra quieta sin ningún error visible. Los ganchos
   `on_*` que archinstall define son los mismos puntos donde arranca cada etapa
   real, así que el progreso sale del propio flujo del instalador y no de una
   heurística.

2. **Aplica los ajustes propios de VasakOS** sobre el sistema recién instalado.
   La alternativa era una lista de comandos de shell en `custom_commands` del
   JSON: quince cadenas sin tests, sin manejo de errores y sin forma de saber
   cuál de las quince falló. Acá cada ajuste es una función con su nombre, su
   error y su línea en el registro.

## El canal de eventos

Se escribe NDJSON —una línea de JSON por evento— en el archivo que indica
`VASAK_INSTALLER_EVENTOS`, y el ayudante lo sigue como un `tail -f`. No se usa la
salida estándar porque ahí escriben también pacman, `mkinitcpio`, `grub-install`
y todo lo que archinstall invoca; una línea de JSON partida por un `print` ajeno
es un evento perdido.

Cada escritura abre, escribe y cierra (`with open(..., 'a')`). Es más lento que
mantener el descriptor abierto y es a propósito: el proceso puede morir en
cualquier momento, y un búfer sin volcar se lleva el último evento — que es
precisamente el que dice dónde falló.

## Contrato con el lado Rust

Los nombres de los pasos son los de `Paso::clave()` en `protocol.rs` y los
nombres de los campos son los de `Progreso`. Agregar un paso es tocar los dos
lados; hay un test en Rust que verifica que los pasos y los catálogos de idioma
no se desincronicen.
"""

import json
import os
import re
import shutil
import tomllib
from pathlib import Path

# La versión de archinstall contra la que está escrito este plugin.
#
# No es opcional, aunque su propio comentario diga que sí: `load_plugin` hace
#
#     if sys.modules[namespace].__archinstall__version__ < float(...)
#
# sin `hasattr` delante, así que un plugin que no la define no arranca — revienta
# con AttributeError antes de que se cargue nada, y la instalación termina en el
# primer segundo.
#
# Tiene que ser un número, no una cadena: se compara con `<` contra un `float`.
# Y el número con el que se compara es `get_version().rsplit(".", 1)[0]`, o sea
# «4» para archinstall 4.4. Si el nuestro es menor, archinstall anota un error y
# sigue; por eso acá va la versión real contra la que se probó.
__archinstall__version__ = 4.4

# ── Canal de eventos ────────────────────────────────────────────────────────

RUTA_EVENTOS = os.environ.get("VASAK_INSTALLER_EVENTOS")

# Los pasos, en el orden en que ocurren. Tienen que coincidir con
# `Paso::clave()` del lado Rust.
PARTICIONAR = "particionar"
MONTAR = "montar"
ESPEJOS = "espejos"
SISTEMA_BASE = "sistemaBase"
ESCRITORIO = "escritorio"
ARRANQUE = "arranque"
USUARIOS = "usuarios"
CONFIGURACION = "configuracion"
VASAKOS = "vasakos"
CIERRE = "cierre"

# El metapaquete del escritorio. Es lo que distingue el `pacstrap` de los
# paquetes elegidos del que arma el sistema base.
METAPAQUETE = "vasakos-desktop"


def _escribir(objeto):
    """Agrega una línea al archivo de eventos.

    Se traga cualquier error a propósito: **el canal de progreso no puede
    matar la instalación**. Si el archivo no se puede escribir, la interfaz se
    queda sin barra pero el sistema se instala igual, y eso es mucho mejor que
    lo contrario. Es la única excepción a la regla de no tragarse errores en
    este archivo.
    """
    if not RUTA_EVENTOS:
        return
    try:
        with open(RUTA_EVENTOS, "a", encoding="utf-8") as archivo:
            archivo.write(json.dumps(objeto, ensure_ascii=False) + "\n")
    except Exception:  # noqa: BLE001
        pass


def progreso(paso, estado, fraccion=None, detalle=None):
    _escribir(
        {
            "type": "progress",
            "paso": paso,
            "estado": estado,
            "fraccion": fraccion,
            "detalle": detalle,
        }
    )


def registrar(linea, nivel="info"):
    _escribir({"type": "log", "nivel": nivel, "linea": linea})


def empezar(paso, detalle=None):
    progreso(paso, "en_curso", None, detalle)


def terminar(paso):
    progreso(paso, "hecho", 1.0, None)


def fallar(paso, error):
    progreso(paso, "fallado", None, str(error))
    registrar(f"falló {paso}: {error}", "error")


# ── Ganchos de archinstall ──────────────────────────────────────────────────
#
# archinstall los busca por nombre con `hasattr`, así que cada uno tiene que
# llamarse exactamente así. Todos devuelven `None` (o `False` donde corresponda)
# para no alterar lo que archinstall hace: son observadores, no reemplazos.
#
# Cuidado: un gancho que devuelve un valor "verdadero" le dice a archinstall que
# el plugin **se encargó** del paso y que no lo haga él. Nunca devolver algo
# distinto de `None` desde acá.


def on_mirrors(mirrors=None):
    """Los espejos ya están elegidos; el pacstrap está por empezar."""
    # El paso de particionado y montaje ya ocurrió cuando archinstall llega acá:
    # `mount_ordered_layout()` corre antes que `set_mirrors()`. No hay gancho
    # para ninguno de los dos, así que se cierran acá — es lo más temprano que
    # se puede afirmar con certeza que salieron bien.
    terminar(PARTICIONAR)
    terminar(MONTAR)
    empezar(ESPEJOS)
    terminar(ESPEJOS)
    empezar(SISTEMA_BASE)


def on_genfstab(installation=None, *_args, **_kwargs):
    """El último gancho de archinstall, y el único con el destino completo.

    Acá van todos los ajustes propios de VasakOS. **No en `on_install`**, y esto
    costó dos instalaciones que terminaban bien y no arrancaban: archinstall
    llama a `on_install` al final de `minimal_installation()`, y el orden de
    `guided.py` es

        línea 103:  minimal_installation()      ← ahí corre on_install
        línea 118:  add_bootloader()
        línea 136:  create_users()              ← ahí nace la cuenta y su $HOME
        línea 146:  add_additional_packages()   ← ahí se instala vasakos-desktop
        línea 184:  genfstab()                  ← ahí corre esto

    En `on_install` no existe todavía ni la cuenta ni casi ninguno de los
    archivos que estos ajustes tocan: `/etc/skel` lo trae
    `vasak-desktop-settings`, el `grub.d` propio también, y la configuración de
    greetd la escribe el hook de `vasak-session-manager` — los tres llegan en la
    línea 146. Sembrar el skel antes de que exista el home, desde un `/etc/skel`
    que todavía está vacío, no hace nada **y no falla**: el síntoma aparece
    recién en el primer inicio de sesión, con una pantalla negra.

    `genfstab()` es la última cosa que hace `guided.py` antes de ofrecer el menú
    de post-instalación, y se llama una sola vez. Llega después de las cuatro:
    cuenta creada, paquetes instalados, gestor de arranque puesto, destino
    todavía montado.

    **No devuelve nada, a propósito.** archinstall corta el bucle de plugins si
    uno devuelve exactamente `True` —`if plugin.on_genfstab(self) is True:
    break`— y aunque hoy seamos el único, devolver algo verdadero por accidente
    dejaría a otro sin correr. El fstab ya está escrito antes de este llamado,
    así que no hay riesgo de quedarse sin él.
    """
    # Los pasos que la interfaz venía mostrando se cierran acá: a esta altura el
    # sistema base y el escritorio están instalados de verdad.
    terminar(SISTEMA_BASE)
    terminar(ESCRITORIO)
    _aplicar_ajustes(installation)


def on_mkinitcpio(installation=None):
    """Se está armando el initramfs."""
    # Ojo con lo que se deduce de acá: este gancho corre **dentro** de
    # `minimal_installation()` (installer.py:978), o sea antes de que existan las
    # cuentas y antes de `add_additional_packages()`. Los otros dos sitios que
    # regeneran el initramfs son de plymouth y de UKI, que acá no se usan. Sirve
    # para mover la barra, no para afirmar que algo ya está instalado — creer eso
    # es lo que dejó los ajustes de VasakOS corriendo sobre un destino vacío.
    #
    # Por eso mismo acá **no** se cierra el escritorio: cerrarlo era decirle a
    # quien mira que ya está instalado cuando todavía faltan tres pasos. Lo abre
    # `on_pacstrap` cuando empieza de verdad y lo cierra `on_genfstab`.
    empezar(ARRANQUE, "initramfs")
    # `False` explícito, no `None`: éste es uno de los ganchos que archinstall
    # interpreta como «el plugin se encargó», y con un valor verdadero saltearía
    # la generación del initramfs y el sistema no arrancaría.
    return False


def on_pacstrap(paquetes=None):
    """Arranca un `pacstrap`. Es lo que dice cuándo empieza el escritorio.

    Se llama en cada `pacstrap`, y son dos: el del sistema base, desde
    `minimal_installation()`, y el de los paquetes elegidos, desde
    `add_additional_packages()`. Se distinguen por la lista: el metapaquete del
    escritorio sólo viene en el segundo.

    **No devuelve nada, y no es un detalle de estilo.** archinstall usa el
    retorno para *reemplazar* la lista de paquetes:

        if result := plugin.on_pacstrap(packages):
            packages = result

    Un valor verdadero devuelto por descuido —un `True`, la propia lista— cambia
    lo que se instala. Con `None` la lista queda intacta.
    """
    if paquetes and METAPAQUETE in paquetes:
        empezar(ESCRITORIO)


def on_add_bootloader(installation=None):
    empezar(ARRANQUE, "gestor de arranque")
    return False


def on_user_create(user=None):
    empezar(USUARIOS, getattr(user, "username", None))


def on_user_created(installation=None, user=None):
    """Un usuario quedó creado. Es el momento de lo que va en su `$HOME`."""
    terminar(ARRANQUE)
    terminar(USUARIOS)
    empezar(CONFIGURACION)
    try:
        _ajustar_usuario(installation, user)
    except Exception as error:  # noqa: BLE001
        # No es fatal: el sistema arranca igual, sólo que el nombre completo no
        # aparece en la pantalla de inicio de sesión. Se registra y se sigue.
        registrar(f"no se pudo ajustar la cuenta: {error}", "warn")


def on_service(service=None):
    registrar(f"habilitando {service}")


def on_timezone(timezone=None):
    registrar(f"zona horaria {timezone}")


def _aplicar_ajustes(installation):
    """Los ajustes propios, sobre un destino ya completo.

    Separado de [`on_genfstab`] para que el gancho quede en una línea y esto se
    pueda leer —y probar— sin el ruido del progreso.
    """
    terminar(CONFIGURACION)
    empezar(VASAKOS)

    destino = _destino(installation)
    if destino is None:
        fallar(VASAKOS, "no se pudo determinar el destino de la instalación")
        return

    # `critico` dice si un fallo de ese ajuste invalida la instalación entera.
    # Sólo la limpieza lo es: los otros dos dejan un sistema que arranca y
    # funciona, apenas con el teclado equivocado o sin poder actualizarse.
    ajustes = (
        ("configuración de las cuentas", _sembrar_skel, False),
        # Con `installation` porque necesita el chroot; las demás sólo miran
        # archivos del destino.
        ("Limine con instantáneas", lambda d: _configurar_limine(d, installation), False),
        # Va después de que Limine genere su `limine.conf`, que es lo que esta
        # comprobación lee para ver si el arranque pide AppArmor.
        ("AppArmor en la línea de arranque", _verificar_apparmor_en_el_arranque, False),
        ("teclado del escritorio", _configurar_teclado_xkb, False),
        ("limpieza del medio live", _limpiar_rastros_del_live, True),
        ("greeter del sistema instalado", _asegurar_greetd, True),
        ("espejos de VasakOS", _asegurar_mirrorlist, False),
    )
    for indice, (nombre, funcion, critico) in enumerate(ajustes):
        progreso(VASAKOS, "en_curso", indice / len(ajustes), nombre)
        try:
            funcion(destino)
            registrar(f"listo: {nombre}")
        except Exception as error:  # noqa: BLE001
            if critico:
                # Se propaga: archinstall aborta y el ayudante informa la
                # instalación como fallida. Es la única forma de que alguien se
                # entere — un aviso en un registro plegado no lo lee nadie, y lo
                # que quedó abierto es acceso de root sin contraseña.
                fallar(VASAKOS, error)
                raise
            # Los demás dejan un sistema que arranca y funciona: se anota y se
            # sigue. Abortar por ellos marcaría como fallida una instalación
            # perfectamente usable, que es peor información que un aviso.
            registrar(f"no se pudo aplicar «{nombre}»: {error}", "warn")

    terminar(VASAKOS)
    empezar(CIERRE)
    terminar(CIERRE)


# ── Los ajustes ─────────────────────────────────────────────────────────────


def _destino(installation):
    """La raíz del sistema instalado, como `Path`.

    archinstall la expone como `.target`, pero el nombre del atributo cambió
    entre versiones mayores y el gancho a veces recibe otra cosa. Se prueban las
    variantes conocidas y, si ninguna sirve, se devuelve `None` en vez de
    adivinar `/mnt`: escribir en `/mnt` sin saber si es el destino es escribir
    en cualquier parte.
    """
    for atributo in ("target", "_target", "mountpoint", "_mountpoint"):
        valor = getattr(installation, atributo, None)
        if valor:
            ruta = Path(valor)
            # Que exista y tenga un `/etc` adentro es lo que confirma que es un
            # sistema instalado y no un punto de montaje vacío.
            if ruta.is_dir() and (ruta / "etc").is_dir():
                return ruta
    return None


def _ajustar_usuario(installation, user):
    """Pone el nombre completo en el campo GECOS de la cuenta.

    Es lo que hace que la pantalla de inicio de sesión diga «Joaquín Decima» y
    no «jdecima». archinstall crea la cuenta sin nombre completo porque su menú
    no lo pide; nuestra interfaz sí, y sería raro pedirlo y perderlo.
    """
    nombre_completo = os.environ.get("VASAK_INSTALLER_NOMBRE_COMPLETO", "").strip()
    usuario = getattr(user, "username", None) or os.environ.get("VASAK_INSTALLER_USUARIO", "")
    if not nombre_completo or not usuario:
        return

    # Los `:` parten los campos de `/etc/passwd`. Uno en el nombre completo
    # correría todo el resto del registro una posición y dejaría la cuenta con
    # el intérprete de comandos equivocado.
    if ":" in nombre_completo or "\n" in nombre_completo:
        registrar("el nombre completo tiene caracteres que no van en /etc/passwd", "warn")
        return

    # Los dos entrecomillados, no sólo el nombre completo. Hoy `commands.rs`
    # revalida el usuario contra `[a-z0-9_-]` antes de llegar acá, así que no hay
    # forma de que un metacarácter pase — pero el valor también puede venir de
    # `os.environ` o de `user.username`, que este archivo no valida, y la
    # seguridad de esta línea no tiene por qué depender de una comprobación que
    # vive en otro proceso.
    installation.arch_chroot(
        f"chfn -f {_entrecomillar(nombre_completo)} {_entrecomillar(usuario)}"
    )


def _configurar_teclado_xkb(destino):
    """Deja el teclado del escritorio igual al que se eligió en el instalador.

    Éste es el ajuste que más se nota si falta, y de la peor manera: archinstall
    configura `KEYMAP` en `/etc/vconsole.conf`, que es el teclado **de la
    consola**. El escritorio corre en Wayland y usa el diseño de XKB, que se
    llama distinto —el latinoamericano es `la-latin1` en consola y `latam` en
    XKB—. Sin esto, alguien elige su teclado, la instalación termina bien, y en
    el primer arranque no puede escribir su contraseña en el greeter.

    El diseño ya viene traducido desde Rust (`teclado.rs`), que es donde está la
    tabla y sus tests.
    """
    diseño = os.environ.get("VASAK_INSTALLER_XKB", "").strip()
    variante = os.environ.get("VASAK_INSTALLER_XKB_VARIANTE", "").strip()
    if not diseño:
        return

    # `/etc/vasak/` es la configuración del escritorio a nivel sistema, que
    # vasak-desktop-settings lee como predeterminado para toda cuenta nueva. Va
    # ahí y no en el `$HOME` del primer usuario para que un segundo usuario
    # creado después también arranque con el teclado correcto.
    directorio = destino / "etc" / "vasak"
    directorio.mkdir(parents=True, exist_ok=True)

    lineas = [
        "# Escrito por el instalador de VasakOS.",
        "# Diseño de teclado de la sesión gráfica (XKB), derivado del mapa de",
        "# consola que se eligió al instalar. Ver /etc/vconsole.conf para la consola.",
        f"XKB_LAYOUT={diseño}",
    ]
    if variante:
        lineas.append(f"XKB_VARIANT={variante}")
    (directorio / "teclado.conf").write_text("\n".join(lineas) + "\n", encoding="utf-8")

    # Y para el greeter, que corre antes de que exista una sesión y por lo tanto
    # antes de que nadie lea la configuración de un usuario.
    entorno = destino / "etc" / "environment.d"
    entorno.mkdir(parents=True, exist_ok=True)
    contenido = [f"XKB_DEFAULT_LAYOUT={diseño}"]
    if variante:
        contenido.append(f"XKB_DEFAULT_VARIANT={variante}")
    (entorno / "90-vasak-teclado.conf").write_text("\n".join(contenido) + "\n", encoding="utf-8")


# Lo que el medio live deja y el sistema instalado no tiene que heredar.
#
# Sale de la lista que aplicaba `shellprocess-final.conf` de calamares, revisada:
# las entradas de sddm y plymouth de ahí ya no aplican —VasakOS usa greetd con
# vasak-session-manager— y estaban borrando archivos que no existen.
#
# Con calamares esta limpieza era el único control: instalaba **copiando el
# squashfs** de la ISO (`unpackfs`), así que el sistema instalado nacía con
# todo lo del medio live adentro. archinstall no copia nada —hace `pacstrap`
# desde los repositorios—, y hoy los cuatro archivos de acá existen sólo en
# `archiso/airootfs/`: ningún paquete los trae, así que en el destino no
# aparecen. Esto queda igual, como red: cuesta nada borrar lo que no está, y el
# día que un paquete empiece a enviar uno de estos archivos el control ya está
# puesto.
#
# Lo que **no** puede estar en esta lista es un archivo que el sistema instalado
# tenga por derecho propio. `etc/greetd/config.toml` estuvo, heredado de la
# época de calamares, y era el único de los cinco que de verdad existía en el
# destino: lo escribe el hook de `vasak-session-manager` durante el pacstrap.
# Borrarlo dejaba el equipo instalado sin greeter. Lo suyo se comprueba en
# `_asegurar_greetd`, que mira el contenido en vez de borrar el archivo.
# Los que **tienen que** desaparecer. Si alguno queda, el sistema instalado le da
# privilegios de root a cualquiera con una sesión abierta, sin pedir contraseña.
#
# Un fallo acá aborta la instalación en vez de anotarse como aviso: entregar un
# sistema diciendo «listo» cuando cualquiera del grupo `wheel` es root sin
# escribir nada es peor que entregar un fallo con su motivo. Un aviso en un
# registro que nadie lee no es una advertencia.
RASTROS_CRITICOS = [
    # sudo sin contraseña para el grupo wheel. En el medio live es lo que permite
    # instalar sin pedir nada; en el sistema instalado es una puerta abierta.
    "etc/sudoers.d/g_wheel",
    # Polkit sin autenticación, del mismo modo que el sudoers.
    "etc/polkit-1/rules.d/49-nopasswd_global.rules",
    # La regla que deja al instalador tomar root sin preguntar. En el medio live
    # es lo que evita un diálogo de contraseña que nadie puede contestar —el
    # usuario live no tiene una—; heredarla en el sistema instalado dejaría a
    # cualquiera del grupo wheel abrir un proceso root sin autenticarse.
    "etc/polkit-1/rules.d/49-vasak-installer.rules",
]

# Andamiaje del arranque de la ISO. Que quede alguno ensucia, no abre nada, así
# que un fallo se anota y la instalación sigue.
RASTROS_COSMETICOS = [
    # Autologin de la consola y la inicialización de las claves de pacman.
    "etc/systemd/system/getty@tty1.service.d",
    "etc/systemd/system/multi-user.target.wants/pacman-init.service",
    "etc/systemd/system/pacman-init.service",
    "etc/systemd/system/etc-pacman.d-gnupg.mount",
    # Los scripts que arrancan la sesión live.
    "root/.automated_script.sh",
    "root/.zlogin",
    "root/.xinitrc",
]


def _quitar(destino, relativo):
    """Borra una ruta del sistema instalado. Devuelve si quedó efectivamente sin ella."""
    ruta = destino / relativo
    # `is_symlink` primero: un enlace roto no es `exists()` pero sí hay que
    # borrarlo, y sin esta comprobación los enlaces de
    # `multi-user.target.wants` quedaban.
    if not ruta.exists() and not ruta.is_symlink():
        return True
    try:
        if ruta.is_dir() and not ruta.is_symlink():
            shutil.rmtree(ruta)
        else:
            ruta.unlink()
    except OSError as error:
        registrar(f"no se pudo quitar /{relativo}: {error}", "error")
        return False

    registrar(f"quitado del sistema instalado: /{relativo}")
    # Se comprueba que de verdad no esté. `rmtree` puede vaciar un directorio y
    # dejarlo, y un `unlink` sobre un montaje puede no fallar y no borrar nada:
    # afirmar que se quitó sin mirar es exactamente lo que no se puede hacer con
    # un archivo que da root.
    return not ruta.exists() and not ruta.is_symlink()


class RastroCriticoPersistente(Exception):
    """Quedó en el sistema instalado un archivo que da privilegios sin autenticar."""


def _limpiar_rastros_del_live(destino):
    """Saca del sistema instalado lo que sólo tenía sentido en la ISO.

    Los de `RASTROS_CRITICOS` no son opcionales: `etc/sudoers.d/g_wheel` le da
    sudo sin contraseña a todo el grupo `wheel`, y las reglas de polkit hacen lo
    mismo por su lado. Si alguno sobrevive, **la instalación se marca como
    fallida**, porque un sistema que se entrega diciendo «listo» y en el que
    cualquiera es root sin escribir nada es peor que uno que falló y lo dice.
    """
    quedaron = [r for r in RASTROS_CRITICOS if not _quitar(destino, r)]

    # Los cosméticos se intentan igual aunque haya fallado un crítico: si al
    # final se aborta, cuanto menos quede del medio live, mejor.
    for relativo in RASTROS_COSMETICOS:
        _quitar(destino, relativo)

    if quedaron:
        raise RastroCriticoPersistente(
            "quedaron en el sistema instalado archivos que dan privilegios sin "
            "autenticación: " + ", ".join(f"/{r}" for r in quedaron)
        )


# El archivo sin el que la sesión gráfica no arranca.
#
# `wayfire.ini` trae `[autostart] 0_env = uwsm finalize`, y de ese `finalize`
# depende todo: la unidad `wayland-wm@` de uwsm es `Type=notify` con
# `TimeoutStartSec=30`, así que sin el aviso de «listo» systemd la da por fallada
# a los treinta segundos y `OnFailure=wayland-session-shutdown.target` se lleva la
# sesión entera. Lo que se ve es una pantalla negra y la vuelta al inicio de
# sesión, medio minuto después, sin un solo mensaje de error.
CONFIG_DE_SESION = ".config/wayfire.ini"


# ── AppArmor ────────────────────────────────────────────────────────────────

# Dónde deja cada gestor de arranque la línea de comandos del kernel.
#
# Se miran todos y no sólo el del cargador en uso, a propósito. Hoy el instalador
# fija `"bootloader": "Limine"`, y la línea de comandos de Limine sale del
# `KERNEL_CMDLINE` de `/etc/default/limine` que escribe `_configurar_limine`. Si
# ese cmdline no pide AppArmor —antes el parámetro lo ponía un drop-in de
# `/etc/default/grub.d/` que sólo GRUB leía—, o si mañana se cambiara de cargador,
# AppArmor se apagaría **sin que nadie se entere**.
#
# Un mecanismo de seguridad que desaparece callado es peor que no tenerlo: nadie
# lo va a extrañar y el sistema se va a seguir describiendo como si lo tuviera.
# Por eso esto no comprueba «el drop-in está», que sería comprobar el mecanismo,
# sino «algo va a pedir AppArmor al arrancar», que es el resultado.
CONFIGS_DE_ARRANQUE = (
    "boot/grub/grub.cfg",
    # systemd-boot: un archivo por entrada.
    "boot/loader/entries",
    "boot/refind_linux.conf",
    "boot/EFI/refind/refind.conf",
    "boot/limine.conf",
    # De acá sale la línea de comandos cuando se generan UKIs.
    "etc/kernel/cmdline",
)

MODULO_LSM = "apparmor"

# `lsm=` lleva la lista entera separada por comas. Se mira ese valor y no un
# `"apparmor" in linea` suelto porque el nombre aparece también en rutas y
# comentarios —`/etc/apparmor.d`, sin ir más lejos—, y ahí la comprobación diría
# que sí sin que nadie hubiera encendido nada.
_LSM = re.compile(r"\blsm=([A-Za-z0-9_,-]+)")


class ApparmorSinActivar(Exception):
    pass


def _pide_apparmor(texto):
    """Si algo en ese texto enciende AppArmor al arrancar."""
    return any(MODULO_LSM in c.group(1).split(",") for c in _LSM.finditer(texto))


def _verificar_apparmor_en_el_arranque(destino):
    """Comprueba que el sistema instalado vaya a arrancar con AppArmor.

    No repara nada: avisa. Un sistema sin AppArmor arranca y funciona igual, así
    que abortar la instalación por esto sería peor información que un aviso —y
    el aviso sale en el registro de la interfaz, no en un archivo que no lee
    nadie—.
    """
    for relativo in CONFIGS_DE_ARRANQUE:
        ruta = destino / relativo
        if ruta.is_dir():
            archivos = sorted(h for h in ruta.iterdir() if h.is_file())
        elif ruta.is_file():
            archivos = [ruta]
        else:
            continue
        for archivo in archivos:
            try:
                contenido = archivo.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            if _pide_apparmor(contenido):
                registrar(f"AppArmor va a quedar activo al arrancar (según /{relativo})")
                return

    raise ApparmorSinActivar(
        "ningún gestor de arranque pide lsm=...,apparmor: el sistema instalado "
        "va a arrancar sin AppArmor"
    )


# El archivo que lee `limine-mkinitcpio-hook` para generar `limine.conf`, y donde
# `limine-snapper-sync` busca sus claves. Según la ArchWiki, lo que diga este
# archivo pisa a `/etc/limine-snapper-sync.conf`, así que todo va acá.
ARCHIVO_LIMINE = "etc/default/limine"

# El hook de initramfs que monta la instantánea como overlay al arrancarla desde
# el menú. Sin él, elegir una instantánea no da un sistema usable. Hay dos formas
# según el estilo del `HOOKS` del destino: `sd-btrfs-overlayfs` si usa los hooks
# de systemd (`systemd`/`sd-*`), `btrfs-overlayfs` si usa los clásicos.
HOOK_OVERLAYFS = "btrfs-overlayfs"
HOOK_OVERLAYFS_SYSTEMD = "sd-btrfs-overlayfs"

# El parámetro de arranque que le dice al kernel que la raíz es el subvolumen `@`
# de btrfs. Sólo va con btrfs; en ext4/xfs rompería el arranque.
ROOTFLAGS_BTRFS = "rootflags=subvol=@"

# Cuántas instantáneas de snapper entran en el menú de arranque de Limine.
MAX_SNAPSHOT_ENTRIES = 3

# La unidad de `limine-snapper-sync` que mantiene el menú al día con snapper. Es
# de **sistema**: archinstall y este plugin corren `systemctl enable` sin
# `--user`, así que una unidad de usuario no se encontraría.
UNIDAD_SNAPPER_SYNC = "limine-snapper-sync.service"

# ── Estilo visual del menú de Limine ────────────────────────────────────────
#
# Los colores salen del esquema `vasak-default` (modo oscuro) de
# `vasak-desktop-settings/usr/share/schemes/vasak-default.json`. Se fijan acá como
# constantes —en vez de leer el JSON del destino en tiempo de instalación— porque
# son la identidad de la marca, no una preferencia del usuario. **Limine quiere el
# hex SIN `#`.**
#
# Las claves de `limine.conf` son las **minúsculas** de Limine moderno (el formato
# `limine.conf`, no el viejo `limine.cfg` en mayúscula). Si una no la toma la
# versión de Limine instalada, se ve en una VM y se corrige acá: están todas
# centralizadas. `term_palette` lleva los 8 colores ANSI (black..white) separados
# por `;`.
LIMINE_TERM_BACKGROUND = "1e1e2e"
LIMINE_TERM_FOREGROUND = "cdd6f4"
LIMINE_TERM_PALETTE = "181825;f38ba8;a6e3a1;f9e2af;89b4fa;eba0ac;89dceb;cdd6f4"
LIMINE_BRANDING = "VasakOS"
LIMINE_TIMEOUT = 5

# El wallpaper por defecto que instala `vasakos-wallpapers` en el sistema (su
# CMake lo deja en `/usr/share/backgrounds/vasakos/`). Se copia **desde el
# destino**, no desde el instalador: no se agrega un asset nuevo.
WALLPAPER_ORIGEN = "usr/share/backgrounds/vasakos/default.jpg"
# A la raíz de la ESP; en `limine.conf`, `boot():` es el volumen del que arrancó
# Limine. shortcut: el `.jpg` se deja tal cual y se asume que Limine moderno lo
# decodifica; si en la VM el fondo sale negro, convertirlo acá a PNG/BMP (que
# Limine soporta desde siempre) antes de copiarlo.
WALLPAPER_EN_ESP = "vasak-wallpaper.jpg"

# El `limine.conf` del destino (en la ESP montada en `/boot`), y las marcas que
# acotan nuestro bloque para poder reescribirlo sin duplicarlo.
LIMINE_CONF = "boot/limine.conf"
MARCA_INICIO = "# >>> VasakOS (generado por el instalador; no editar) >>>"
MARCA_FIN = "# <<< VasakOS <<<"


# Dónde deja archinstall el `limine.conf` con el cmdline ya correcto —el que
# computa `_get_kernel_params`: `cryptdevice=…:root root=/dev/mapper/root` en
# LUKS, los de LVM, `resume=`, `root` real, `rootflags=subvol=@`, `rootfstype`—.
# **No es `/boot/limine.conf`**: en UEFI va en el subdirectorio del binario
# (`EFI/arch-limine/`) y en BIOS en `/boot/limine/`. Se prueban las dos; `removable`
# va en `false`, así que no se usa `EFI/BOOT/`.
#
# Y es también la config ESTÁTICA que hay que retirar al terminar (ver
# `_reconciliar_limine`): el binario de Limine lee el primer `limine.conf` de su
# volumen —justo éste, el del directorio del binario— antes que nuestro
# `boot/limine.conf`. Si no se quita, nada de lo nuestro (cmdline con AppArmor,
# instantáneas, estilo) llega al arranque.
LIMINE_CONF_ARCHINSTALL = (
    "boot/EFI/arch-limine/limine.conf",
    "boot/limine/limine.conf",
)

# El `bootmgfw.efi` de un Windows instalado en la misma ESP. `FIND_BOOTLOADERS=yes`
# de limine-entry-tool 1.41.0 no lo detecta —y listar «Windows Boot Manager» en
# `BOOT_ORDER` no crea la entrada—, así que si está se agrega a mano una entrada de
# chainload. `boot():` es la partición del `limine.conf`, la ESP compartida donde
# Windows deja su cargador.
WINDOWS_EFI = "boot/EFI/Microsoft/Boot/bootmgfw.efi"
WINDOWS_EFI_EN_LIMINE = "boot():/EFI/Microsoft/Boot/bootmgfw.efi"
WIN_INICIO = "# >>> VasakOS Windows (generado por el instalador; no editar) >>>"
WIN_FIN = "# <<< VasakOS Windows <<<"


def _cmdline_base_de_archinstall(destino):
    """El cmdline que archinstall ya computó, leído de **su** `limine.conf`.

    Es la fuente de verdad del `cryptdevice`, el `root` real, los parámetros de
    LVM y el `resume`: reconstruirlos a mano —como hacía la versión anterior con
    `root=UUID=<fstab>`— **tira** esos parámetros, y como `KERNEL_CMDLINE[default]`
    reemplaza el cmdline, una instalación cifrada o LVM queda sin poder
    desencriptar/montar la raíz, o sea sin arrancar.

    `add_bootloader()` corre antes que `genfstab()` en archinstall, así que cuando
    este gancho se ejecuta el archivo ya está. Se toma el primer `cmdline:` (la
    entrada por defecto). `None` si no se encontró ninguno.
    """
    for relativo in LIMINE_CONF_ARCHINSTALL:
        try:
            texto = (destino / relativo).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for linea in texto.splitlines():
            despojada = linea.strip()
            if despojada.startswith("cmdline:"):
                return despojada[len("cmdline:") :].strip()
    return None


def _cmdline_con_extras(base, es_btrfs):
    """Al cmdline base de archinstall le agrega lo nuestro sin pisar lo suyo.

    `lsm=…,apparmor` va **siempre** y al final (en el cmdline del kernel gana el
    último `lsm=`); es lo que mantiene AppArmor, que con GRUB venía de un drop-in
    que Limine no lee. `quiet`/`splash` y —en btrfs— `rootflags=subvol=@` se
    agregan **sólo si faltan**: archinstall ya suele traer el `rootflags`, el
    `root` real y el `cryptdevice`, que es justo lo que no hay que duplicar ni
    reconstruir. Función pura para poder probarla.
    """
    tokens = base.split()
    extra = []
    if es_btrfs and ROOTFLAGS_BTRFS not in tokens:
        extra.append(ROOTFLAGS_BTRFS)
    for opcion in ("quiet", "splash"):
        if opcion not in tokens:
            extra.append(opcion)
    lsm = "lsm=landlock,lockdown,yama,integrity,bpf,apparmor"
    return " ".join(tokens + extra + [lsm])


def _fs_de_la_raiz(destino):
    """El tipo de sistema de archivos de la raíz, del `fstab` (3er campo de `/`).

    Decide qué lleva el cmdline y qué pasos son sólo-btrfs. `None` si no se pudo
    leer la línea de `/`: ahí se trata como «no btrfs», que es lo conservador
    —sin `rootflags=subvol=@`, que es lo único que rompería un arranque no-btrfs—.
    """
    fstab = destino / "etc" / "fstab"
    try:
        texto = fstab.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    for linea in texto.splitlines():
        campos = linea.split()
        if len(campos) >= 3 and campos[1] == "/":
            return campos[2]
    return None


def _escribir_default_limine(destino, es_btrfs):
    """Escribe `/etc/default/limine` **heredando** el cmdline de archinstall.

    El cmdline **no se reconstruye**: se parte del que ya computó archinstall (con
    `cryptdevice`/LVM/`resume`/`root` real) y sólo se le agrega lo nuestro —el
    `lsm` de AppArmor, y `quiet splash`/`rootflags=subvol=@` si faltan—. Reconstruir
    `root=UUID=<fstab>` dejaba sin arrancar las instalaciones cifradas y LVM.

    Si no se encuentra ese cmdline base, se cae a `+=`, que **sólo agrega** lo
    nuestro a lo que detecte limine-entry-tool, sin pisar nada —nunca se escribe un
    `root=`/`cryptdevice` a mano—. El `lsm` de AppArmor queda en los dos caminos.

    `FIND_BOOTLOADERS=yes` detecta Windows y otros Linux (reemplaza al `os-prober`
    de GRUB) y `BOOT_ORDER` pone a VasakOS primero y deja las instantáneas al final.
    """
    lsm = "lsm=landlock,lockdown,yama,integrity,bpf,apparmor"
    base = _cmdline_base_de_archinstall(destino)
    if base is not None:
        cmdline_line = f'KERNEL_CMDLINE[default]="{_cmdline_con_extras(base, es_btrfs)}"'
    else:
        # shortcut: no se encontró el limine.conf de archinstall; se usa `+=` para
        # no pisar un cmdline que no conocemos (cryptdevice/LVM). Depende de que
        # limine-entry-tool herede bien el cmdline base en el chroot: confirmar en VM.
        registrar(
            "no se encontró el cmdline de archinstall: se agrega lo de VasakOS con "
            "«+=» sin pisar el base",
            "warn",
        )
        agregados = ([ROOTFLAGS_BTRFS] if es_btrfs else []) + ["quiet", "splash", lsm]
        cmdline_line = f'KERNEL_CMDLINE[default]+=" {" ".join(agregados)}"'
    lineas = [
        "# Escrito por el instalador de VasakOS.",
        'ESP_PATH="/boot"',
        cmdline_line,
        "FIND_BOOTLOADERS=yes",
        'BOOT_ORDER="VasakOS, *, Windows Boot Manager, Snapshots"',
        # De limine-snapper-sync. Va acá porque /etc/default/limine pisa a
        # /etc/limine-snapper-sync.conf.
        f"MAX_SNAPSHOT_ENTRIES={MAX_SNAPSHOT_ENTRIES}",
    ]
    archivo = destino / ARCHIVO_LIMINE
    archivo.parent.mkdir(parents=True, exist_ok=True)
    archivo.write_text("\n".join(lineas) + "\n", encoding="utf-8")


def _hooks_con_overlayfs(hooks):
    """Dada la lista de hooks de mkinitcpio, devuelve la lista con el de overlayfs.

    Elige `sd-btrfs-overlayfs` si el `HOOKS` usa el estilo systemd (`systemd` o
    algún `sd-*`) y `btrfs-overlayfs` si no. Devuelve `None` si el hook que
    corresponde ya está —no se duplica—. Separado de la escritura para poder
    probarlo sin tocar archivos.
    """
    estilo_systemd = "systemd" in hooks or any(h.startswith("sd-") for h in hooks)
    hook = HOOK_OVERLAYFS_SYSTEMD if estilo_systemd else HOOK_OVERLAYFS
    if hook in hooks:
        return None
    nuevos = list(hooks)
    # Inmediatamente después de `filesystems`, como pide el README del hook: el
    # overlay se monta sobre el sistema de archivos de la raíz, así que ése tiene
    # que estar montado justo antes. Si no estuviera `filesystems` (configuración
    # rara), al final, que es lo menos malo.
    if "filesystems" in nuevos:
        nuevos.insert(nuevos.index("filesystems") + 1, hook)
    else:
        nuevos.append(hook)
    return nuevos


def _agregar_hook_overlayfs(destino):
    """Suma el hook de overlayfs al `HOOKS` de `/etc/mkinitcpio.conf` del destino."""
    conf = destino / "etc" / "mkinitcpio.conf"
    try:
        texto = conf.read_text(encoding="utf-8")
    except OSError as error:
        registrar(f"no se pudo leer mkinitcpio.conf: {error}", "warn")
        return

    coincidencia = re.search(r"^HOOKS=\((.*?)\)\s*$", texto, re.MULTILINE)
    if coincidencia is None:
        registrar("no se encontró la línea HOOKS=(...) en mkinitcpio.conf", "warn")
        return

    hooks = coincidencia.group(1).split()
    nuevos = _hooks_con_overlayfs(hooks)
    if nuevos is None:
        return
    nueva_linea = f"HOOKS=({' '.join(nuevos)})"
    texto = texto[: coincidencia.start()] + nueva_linea + texto[coincidencia.end() :]
    conf.write_text(texto, encoding="utf-8")
    registrar(f"hook de overlayfs agregado a mkinitcpio.conf: {nuevos[-1]}")


def _copiar_wallpaper(destino):
    """Copia el wallpaper por defecto del sistema a la raíz de la ESP.

    Devuelve la ruta estilo `boot():/...` para `limine.conf`, o `None` si el
    paquete `vasakos-wallpapers` no dejó el archivo en el destino —en cuyo caso
    el menú queda con su fondo liso, que no es un error—.
    """
    origen = destino / WALLPAPER_ORIGEN
    if not origen.is_file():
        registrar(f"no está /{WALLPAPER_ORIGEN}: el menú de Limine queda sin fondo", "warn")
        return None
    try:
        shutil.copyfile(origen, destino / "boot" / WALLPAPER_EN_ESP)
    except OSError as error:
        registrar(f"no se pudo copiar el wallpaper a la ESP: {error}", "warn")
        return None
    return f"boot():/{WALLPAPER_EN_ESP}"


def _bloque_branding_limine(wallpaper=None):
    """El bloque de configuración general de Limine con la identidad de VasakOS.

    Acotado entre marcas para poder reescribirlo sin duplicarlo. La línea del
    `wallpaper` sólo va si el archivo se copió: una ruta a un fondo que no está
    deja el menú en negro.
    """
    lineas = [
        MARCA_INICIO,
        f"timeout: {LIMINE_TIMEOUT}",
        f"interface_branding: {LIMINE_BRANDING}",
        f"term_palette: {LIMINE_TERM_PALETTE}",
        f"term_background: {LIMINE_TERM_BACKGROUND}",
        f"term_foreground: {LIMINE_TERM_FOREGROUND}",
    ]
    if wallpaper:
        lineas.append(f"wallpaper: {wallpaper}")
    lineas.append(MARCA_FIN)
    return "\n".join(lineas)


def _conf_con_bloque(conf_texto, bloque):
    """Pone `bloque` al tope de `conf_texto`, reemplazando el que hubiera.

    Idempotente: si ya están las marcas, saca el bloque viejo —esté donde esté— y
    pone el nuevo al tope; si no, lo antepone. Reaplicarlo da el mismo texto, así
    que reinstalar sobre el mismo destino no va dejando bloques ni líneas en
    blanco de más. Función pura para poder probarla sin tocar archivos.
    """
    inicio = conf_texto.find(MARCA_INICIO)
    fin = conf_texto.find(MARCA_FIN, inicio) if inicio != -1 else -1
    if inicio != -1 and fin != -1:
        resto = conf_texto[:inicio] + conf_texto[fin + len(MARCA_FIN) :]
    else:
        resto = conf_texto
    resto = resto.strip("\n")
    return bloque + "\n\n" + resto + "\n" if resto else bloque + "\n"


def _escribir_branding_limine(destino):
    """Pone el estilo de VasakOS al tope de `limine.conf` del destino.

    Corre **después** de `limine-update`, que es el que genera `limine.conf` con
    las entradas. Por el README de limine-entry-tool esa herramienta gestiona sólo
    las ENTRADAS, así que este bloque general al tope sobrevive a las
    regeneraciones siguientes; conviene confirmarlo en una VM.
    """
    conf = destino / LIMINE_CONF
    if not conf.is_file():
        # `limine-update` tendría que haberlo creado; si no está, algo falló antes
        # y poner sólo el estilo daría un menú sin entradas.
        registrar(f"no está /{LIMINE_CONF}: no se aplica el estilo de VasakOS", "warn")
        return
    wallpaper = _copiar_wallpaper(destino)
    bloque = _bloque_branding_limine(wallpaper)
    conf.write_text(_conf_con_bloque(conf.read_text(encoding="utf-8"), bloque), encoding="utf-8")
    registrar("estilo de VasakOS aplicado al menú de Limine")


# ── Entrada de Windows (dual-boot) ───────────────────────────────────────────
#
# Las entradas de menú van **después** del bloque general de arriba, así que ésta
# se agrega al final del `limine.conf`, acotada entre marcas para reescribirla sin
# duplicarla. No persiste necesariamente a una regeneración posterior de
# `limine-update` —eso lo gestiona limine-entry-tool, que es justo lo que hoy no
# detecta Windows—: deja el dual-boot resuelto al menos en el primer arranque.
def _bloque_windows():
    """El bloque de la entrada de chainload de Windows para `limine.conf`."""
    return "\n".join(
        [
            WIN_INICIO,
            "/Windows",
            "    protocol: efi_chainload",
            f"    path: {WINDOWS_EFI_EN_LIMINE}",
            WIN_FIN,
        ]
    )


def _conf_con_entrada_windows(conf_texto, bloque):
    """Pone `bloque` al **final** de `conf_texto`, reemplazando el que hubiera.

    Idempotente como `_conf_con_bloque`, pero al final en vez de al tope: la
    entrada de Windows es una entrada de menú, y esas van después del bloque
    general. Función pura para poder probarla sin tocar archivos.
    """
    inicio = conf_texto.find(WIN_INICIO)
    fin = conf_texto.find(WIN_FIN, inicio) if inicio != -1 else -1
    if inicio != -1 and fin != -1:
        resto = conf_texto[:inicio] + conf_texto[fin + len(WIN_FIN) :]
    else:
        resto = conf_texto
    resto = resto.strip("\n")
    return resto + "\n\n" + bloque + "\n" if resto else bloque + "\n"


def _agregar_entrada_windows(destino):
    """Agrega la entrada de chainload de Windows al `limine.conf`, si hay Windows.

    Sólo si existe el `bootmgfw.efi` en la ESP del destino. Corre después de
    `_escribir_branding_limine`, sobre el `limine.conf` que ya tiene las entradas
    de Linux que generó `limine-update`.
    """
    conf = destino / LIMINE_CONF
    if not conf.is_file():
        return
    if not (destino / WINDOWS_EFI).is_file():
        return
    conf.write_text(
        _conf_con_entrada_windows(conf.read_text(encoding="utf-8"), _bloque_windows()),
        encoding="utf-8",
    )
    registrar("Windows detectado: entrada de arranque agregada al menú de Limine")


# ── Reconciliar las rutas del `limine.conf` ──────────────────────────────────
#
# El binario de Limine que instala archinstall vive en `boot/EFI/arch-limine/`
# (UEFI) o arranca por `limine bios-install` (BIOS), y lee el **primer**
# `limine.conf` de su volumen: el que archinstall deja estático al lado del
# binario (`boot/EFI/arch-limine/limine.conf`) o en `boot/limine/limine.conf`.
# Ese archivo gana sobre nuestro `boot/limine.conf` —que es un candidato
# posterior—, así que sin esto el cmdline con AppArmor, el menú de instantáneas y
# el estilo de VasakOS **nunca llegan al arranque**: quedan en un archivo que el
# cargador no mira.
#
# El arreglo es quitar esa config estática. Al faltar, Limine cae al siguiente
# candidato de su volumen, que es nuestro `boot/limine.conf` —el que
# `limine-update` regenera en cada actualización de kernel, así que el arreglo
# se sostiene en el tiempo—. Se conservan el binario (`BOOTX64.EFI`) y el
# `limine-bios.sys`: sólo se borra el `limine.conf` de más.
#
# **Con guarda**: se hace sólo si nuestro `boot/limine.conf` ya tiene una entrada
# de Linux arrancable. Si la generación falló, se deja la de archinstall, que
# arranca aunque sin lo nuestro: nunca se deja el sistema sin un `limine.conf`
# con una entrada de Linux.
_PROTOCOLO = re.compile(r"^\s*protocol:\s*(\S+)", re.MULTILINE)


def _tiene_entrada_arrancable(texto):
    """Si el `limine.conf` tiene al menos una entrada de Linux (no un chainload).

    Un `protocol: efi_chainload` (Windows) no cuenta: si lo único que quedó es la
    entrada de Windows, quitar la config de archinstall dejaría el sistema sin
    poder arrancar Linux.
    """
    return any(m.group(1) in ("linux", "efi") for m in _PROTOCOLO.finditer(texto))


def _reconciliar_limine(destino):
    """Quita la config estática de archinstall que ensombrece a la nuestra."""
    conf = destino / LIMINE_CONF
    try:
        nuestro = conf.read_text(encoding="utf-8")
    except OSError:
        registrar(
            f"no está /{LIMINE_CONF}: no se toca la config de archinstall "
            "(el sistema arranca con la de archinstall)",
            "warn",
        )
        return
    if not _tiene_entrada_arrancable(nuestro):
        registrar(
            f"/{LIMINE_CONF} no tiene una entrada de Linux arrancable: se deja la "
            "config de archinstall para no dejar el sistema sin arranque",
            "warn",
        )
        return
    for relativo in LIMINE_CONF_ARCHINSTALL:
        estatica = destino / relativo
        if not estatica.is_file():
            continue
        try:
            estatica.unlink()
        except OSError as error:
            registrar(f"no se pudo quitar /{relativo}: {error}", "warn")
            continue
        registrar(f"quitada la config estática de Limine en /{relativo}")


def _chroot(installation, orden, detalle):
    """Corre una orden en el chroot del destino anunciándola antes en el log.

    Los pasos de Limine son varios `arch_chroot` seguidos y silenciosos; si uno
    se cuelga, el log quedaba sin una sola línea que dijera en cuál. La línea de
    «antes» es la que identifica el paso: un comando colgado no retorna, así que
    sólo sirve haberlo anunciado antes de correrlo. La salida de cada comando
    queda en el `install.log` de archinstall (`archinstall share-log`)."""
    registrar(detalle)
    return installation.arch_chroot(orden)


def _configurar_limine(destino, installation):
    """Configura Limine sobre el sistema instalado, según el sistema de archivos.

    archinstall, con `"bootloader": "Limine"`, instala el binario, lo copia a la
    ESP y crea la entrada EFI/BIOS, pero deja una `limine.conf` estática: sin
    `FIND_BOOTLOADERS`, sin el estilo de VasakOS y —con btrfs— sin el menú de
    instantáneas ni el hook de overlayfs. Esa integración la hacen
    `limine-mkinitcpio-hook` y `limine-snapper-sync` a partir de
    `/etc/default/limine`, que archinstall no escribe. Acá se escribe esa
    configuración y se regenera para que lo generado pise la estática.

    **Lo de las instantáneas es sólo-btrfs.** archinstall sólo arma snapper
    cuando la raíz tiene el subvolumen `@` (btrfs); en ext4 o xfs no hay
    subvolúmenes, así que ni el `rootflags=subvol=@` del cmdline, ni el hook de
    overlayfs, ni `limine-snapper-sync` tienen sentido —y el primero dejaría un
    sistema que no arranca—. El estilo del menú, en cambio, va en todos los casos.

    Si falla no se aborta: el sistema arranca igual con el menú básico que dejó
    archinstall.
    """
    es_btrfs = _fs_de_la_raiz(destino) == "btrfs"

    _escribir_default_limine(destino, es_btrfs)
    # El hook de overlayfs sólo sirve para arrancar una instantánea, y eso es
    # btrfs. En ext4/xfs no se toca el initramfs más que para regenerarlo.
    if es_btrfs:
        _agregar_hook_overlayfs(destino)

    # Regenera el initramfs —que dispara el hook que reescribe `limine.conf`
    # desde `/etc/default/limine`— y, por las dudas, el `limine-update` del hook.
    #
    # El binario real por ruta absoluta, no `mkinitcpio` a secas: `limine-mkinitcpio-hook`
    # instala un wrapper en `/usr/local/bin/mkinitcpio` que, con `-P`, pregunta
    # «Would you like to run 'limine-mkinitcpio' now? [Y/n]» con un `read` — y en
    # el chroot del instalador no hay nadie que conteste, así que la instalación
    # se cuelga ahí sin que se vea el prompt. La actualización del menú la hace el
    # `limine-update` de la línea siguiente.
    _chroot(
        installation,
        "/usr/bin/mkinitcpio -P",
        "regenerando el initramfs del sistema instalado (mkinitcpio -P)… puede tardar",
    )
    _chroot(installation, "limine-update", "actualizando el menú de Limine (limine-update)…")
    # Estilo de VasakOS al tope de `limine.conf`, ya con las entradas que generó
    # `limine-update`. No depende del sistema de archivos: va siempre.
    registrar("aplicando el estilo de VasakOS al menú de Limine…")
    _escribir_branding_limine(destino)
    # Entrada de Windows para el dual-boot, si lo hay: `FIND_BOOTLOADERS` de
    # limine-entry-tool 1.41.0 no lo detecta.
    _agregar_entrada_windows(destino)
    # Que el binario de Limine lea NUESTRA config y no la estática de archinstall,
    # que de otro modo la ensombrece y deja todo lo de arriba sin efecto.
    _reconciliar_limine(destino)
    # `limine-snapper-sync` mantiene el menú al día con snapper, que sólo existe
    # con btrfs: en ext4/xfs no hay instantáneas que sincronizar.
    if es_btrfs:
        _chroot(
            installation,
            f"systemctl enable {UNIDAD_SNAPPER_SYNC}",
            "habilitando la sincronización de instantáneas (limine-snapper-sync)…",
        )

    registrar(
        "Limine configurado con instantáneas arrancables"
        if es_btrfs
        else "Limine configurado (sin instantáneas: la raíz no es btrfs)"
    )


def _sembrar_skel(destino):
    """Copia a cada cuenta lo que le falte de `/etc/skel`.

    # Por qué hace falta

    `/etc/skel` se copia cuando **se crea** la cuenta, y archinstall crea los
    usuarios *antes* de instalar los paquetes. En `guided.py`:

        line 136:  installation.create_users(...)
        line 146:  installation.add_additional_packages(...)

    O sea que cuando nace la cuenta, `/etc/skel` tiene nada más que lo de `base`:
    `vasak-desktop-settings` —que es quien trae `wayfire.ini`, la configuración de
    GTK y el resto— se instala diez líneas después. El home queda vacío y nadie lo
    nota hasta el primer inicio de sesión, que termina en una pantalla negra.

    `vasak-config-migrate` no lo tapa, y está bien que no: **no crea archivos que
    falten** —«puede que no use ese componente, y crearle configuración que no
    pidió es justo lo contrario de esto»—. Migrar y sembrar son dos cosas
    distintas; sembrar es de acá, que es el único momento en que el destino está
    completo y montado.

    # Qué hace y qué no

    Copia sólo **lo que no está**. Nada se sobrescribe: si alguien ya tiene un
    `wayfire.ini` propio —imposible en una instalación nueva, pero esto también
    corre si se reinstala sobre un `/home` existente— se deja intacto.

    Los dueños salen del propio directorio del home, no de `/etc/passwd`: es el
    mismo dato y no hay que parsear nada.
    """
    skel = destino / "etc" / "skel"
    if not skel.is_dir():
        registrar("no hay /etc/skel que copiar", "warn")
        return

    hogares = destino / "home"
    if not hogares.is_dir():
        registrar("el sistema instalado no tiene /home", "warn")
        return

    for hogar in sorted(hogares.iterdir()):
        if not hogar.is_dir() or hogar.is_symlink():
            continue
        try:
            duenio = hogar.stat()
        except OSError as error:
            registrar(f"no se pudo mirar {hogar.name}: {error}", "warn")
            continue

        copiados = _copiar_lo_que_falte(skel, hogar, duenio.st_uid, duenio.st_gid)
        registrar(f"{hogar.name}: {copiados} archivo(s) de /etc/skel")

        # Y se comprueba lo que de verdad importa. Un fallo acá no aborta la
        # instalación —el sistema arranca y se entra por consola— pero tiene que
        # quedar dicho, porque el síntoma no se parece en nada a la causa.
        if (skel / CONFIG_DE_SESION).is_file() and not (hogar / CONFIG_DE_SESION).is_file():
            registrar(
                f"{hogar.name} quedó sin {CONFIG_DE_SESION}: la sesión gráfica no va a arrancar",
                "error",
            )


def _copiar_lo_que_falte(origen, destino_dir, uid, gid):
    """Copia recursivamente lo que no exista en el destino. Devuelve cuántos."""
    copiados = 0
    for entrada in sorted(origen.iterdir()):
        objetivo = destino_dir / entrada.name

        if entrada.is_dir() and not entrada.is_symlink():
            if not objetivo.exists():
                objetivo.mkdir(parents=True)
                os.chown(objetivo, uid, gid)
                shutil.copymode(entrada, objetivo)
            copiados += _copiar_lo_que_falte(entrada, objetivo, uid, gid)
            continue

        # Un enlace se recrea como enlace: seguirlo copiaría el contenido y
        # dejaría dos archivos donde el paquete quiso uno.
        if entrada.is_symlink():
            if not objetivo.exists() and not objetivo.is_symlink():
                os.symlink(os.readlink(entrada), objetivo)
                copiados += 1
            continue

        if objetivo.exists():
            continue
        shutil.copy2(entrada, objetivo)
        os.chown(objetivo, uid, gid)
        copiados += 1

    return copiados


class AutologinHeredado(Exception):
    """El sistema instalado abre sesión sola con una cuenta que no está."""


def _usuarios_de(destino):
    """Las cuentas del sistema instalado, según su propio `/etc/passwd`.

    `None` si no se pudo leer, que no es lo mismo que «no hay ninguna» y por eso
    no se responde con un conjunto vacío: quien pregunta tiene que poder
    distinguir «esta cuenta no existe» de «no sé qué cuentas hay».
    """
    try:
        texto = (destino / "etc" / "passwd").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    return {linea.split(":", 1)[0] for linea in texto.splitlines() if ":" in linea}


def _cuerpo_de_initial_session(texto):
    """El cuerpo de la tabla `[initial_session]`, o `None` si no está.

    Sólo se usa cuando `tomllib` no pudo leer el archivo, así que el texto
    puede estar roto y no se le puede pedir que lo interprete. Se recorre
    línea a línea: la tabla termina en el primer comienzo de línea que abre
    otra tabla, que es lo mismo que separaba las dos en la versión anterior
    con expresión regular.

    Devolver el cuerpo crudo y no sólo el `user` deja la búsqueda de la
    clave para quien llama, igual que antes.
    """
    lineas = texto.splitlines()

    inicio = None
    for indice, linea in enumerate(lineas):
        if linea == "[initial_session]":
            inicio = indice + 1
            break
    if inicio is None:
        return None

    cuerpo = []
    for linea in lineas[inicio:]:
        if linea.startswith("["):
            break
        cuerpo.append(linea)

    return "\n".join(cuerpo)


def _leer_greetd(config):
    """Qué dice la configuración de greetd: si se entiende, y a quién le abre sola.

    Devuelve `(legible, autologin)`.

    Las dos cosas hacen falta por separado y por motivos distintos. `autologin`
    es la cuenta que entra sin escribir contraseña, y `None` ahí es lo que
    corresponde en un sistema instalado. `legible` es si greetd va a poder
    cargar el archivo: uno que no parsea deja el equipo sin pantalla de login
    igual que si faltara, y eso no se puede confundir con «está bien y no tiene
    autologin», que es lo mismo que devolvería mirando sólo la primera mitad.
    """
    try:
        texto = config.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False, None

    try:
        inicial = tomllib.loads(texto).get("initial_session")
    except tomllib.TOMLDecodeError:
        # Un archivo que no parsea puede tener el autologin adentro igual, y
        # darlo por «no hay» sería justo el error que este control existe para
        # evitar. Se busca la sección a mano, como hace con `sed` el hook de
        # vasak-session-manager.
        seccion = _cuerpo_de_initial_session(texto)
        if seccion is None:
            return False, None
        usuario = re.search(r'^\s*user\s*=\s*"([^"]*)"', seccion, re.MULTILINE)
        return False, (usuario.group(1) if usuario else None)

    if not isinstance(inicial, dict):
        return True, None
    usuario = inicial.get("user")
    return True, (usuario if isinstance(usuario, str) and usuario else None)


def _autologin_de(config):
    """La cuenta a la que greetd le abre sesión sin pedir nada, o `None`."""
    return _leer_greetd(config)[1]


def _asegurar_greetd(destino):
    """Que el equipo instalado pida quién sos, y que tenga con qué preguntarlo.

    Son dos cosas y las dos se rompen calladas.

    La primera es que no herede el **autologin** del medio live, que abre la
    sesión del usuario `vasak` sin contraseña. En el destino esa cuenta no
    existe, así que además de ser autologin no funciona: el arranque queda en un
    bucle de login que falla.

    La segunda es que quede una configuración. Antes esto se resolvía borrando
    `etc/greetd/config.toml`, y con calamares —que instalaba copiando el
    squashfs de la ISO— tenía sentido, porque el archivo que había ahí era el
    del live. Con archinstall el destino se arma con `pacstrap` y ese archivo lo
    escribe el hook de `vasak-session-manager`: borrarlo dejaba el equipo
    instalado sin greeter, es decir sin forma de entrar. Por eso ahora se mira
    el contenido, y el arreglo es reemplazar, no quitar.
    """
    config = destino / "etc" / "greetd" / "config.toml"
    referencia = destino / "usr" / "share" / "vasak-session-manager" / "greetd.toml"

    if not config.exists():
        # Sin configuración greetd arranca y no sabe qué levantar. Que falte es
        # raro —el hook la escribe—, pero si falta, ponerla es barato.
        if not referencia.exists():
            registrar("greetd quedó sin configuración y no hay referencia que copiar", "warn")
            return
        config.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(referencia, config)
        registrar("greetd no tenía configuración: se puso la de vasak-session-manager")
        return

    legible, usuario = _leer_greetd(config)

    if not legible:
        # Un archivo que greetd no puede cargar deja el equipo sin pantalla de
        # login, lo mismo que si faltara, así que se trata igual. Si hay
        # referencia se pone y no queda nada más que mirar; si no la hay, se
        # sigue: puede que la sección de autologin se haya encontrado a mano, y
        # sacarla importa más que dejar el archivo prolijo.
        if referencia.exists():
            shutil.copyfile(referencia, config)
            registrar(
                "la configuración de greetd no se entiende: se puso la de "
                "vasak-session-manager"
            )
            return
        registrar(
            "la configuración de greetd no se entiende y no hay referencia que "
            "poner en su lugar",
            "warn",
        )

    if usuario is None:
        return

    cuentas = _usuarios_de(destino)
    if cuentas is not None and usuario in cuentas:
        # La cuenta existe: no es el rastro del live, es una decisión. Cambiarla
        # sería pisar lo que alguien pidió.
        registrar(f"greetd abre sesión sola con «{usuario}», que existe: se deja como está")
        return

    if referencia.exists():
        shutil.copyfile(referencia, config)
        registrar(
            f"greetd abría sesión sola con «{usuario}», que no existe en el sistema "
            "instalado: se puso la configuración de vasak-session-manager"
        )
    else:
        # Sin referencia hay que elegir, y se elige que no abra sesión sola: un
        # equipo al que no se puede entrar se arregla; uno que entra solo, no se
        # nota.
        config.unlink()
        registrar(
            f"greetd abría sesión sola con «{usuario}», que no existe, y no hay "
            "referencia que poner en su lugar: se quitó la configuración",
            "warn",
        )

    quedo = _leer_greetd(config)[1] if config.exists() else None
    if quedo is not None:
        raise AutologinHeredado(
            f"el sistema instalado sigue abriendo sesión sola con «{quedo}», una "
            "cuenta que no existe"
        )


def _asegurar_mirrorlist(destino):
    """Comprueba que el repositorio de VasakOS quedó en el `pacman.conf`.

    archinstall escribe la sección desde `custom_repositories`, así que esto no
    la agrega: **verifica**. Si por un cambio de su esquema la sección no
    quedara, el sistema instalado no podría actualizar ningún paquete de
    VasakOS, y eso se descubriría semanas después con un `pacman -Syu` que no
    trae nada.
    """
    pacman_conf = destino / "etc" / "pacman.conf"
    if not pacman_conf.is_file():
        raise FileNotFoundError("no hay /etc/pacman.conf en el sistema instalado")

    contenido = pacman_conf.read_text(encoding="utf-8")
    if re.search(r"^\s*\[vasakos\]", contenido, re.MULTILINE):
        return

    # El `Include` sólo se escribe si el archivo al que apunta existe.
    #
    # `pacman` **aborta** cuando un `Include` apunta a un archivo que no está: no
    # es que ignore ese repositorio, es que no corre en absoluto. Y esta rama se
    # ejecuta justamente cuando algo salió distinto de lo previsto, que es la
    # misma situación en la que `vasakos-mirrorlist` puede no haberse instalado.
    #
    # Sin repositorio de VasakOS, el sistema no puede actualizar sus aplicaciones
    # —recuperable, se arregla agregando la sección a mano—. Con un `pacman.conf`
    # roto no se puede instalar nada, ni siquiera lo que haría falta para
    # arreglarlo.
    mirrorlist = destino / "etc" / "pacman.d" / "vasakos-mirrorlist"
    if not mirrorlist.is_file():
        registrar(
            "archinstall no escribió el repositorio [vasakos] y falta "
            "/etc/pacman.d/vasakos-mirrorlist: no se agrega la sección, porque un "
            "Include a un archivo inexistente hace abortar a pacman entero",
            "error",
        )
        return

    registrar(
        "archinstall no escribió el repositorio [vasakos] en pacman.conf; "
        "el instalador lo agrega",
        "warn",
    )
    with open(pacman_conf, "a", encoding="utf-8") as archivo:
        # `Required TrustAll` y no `Required DatabaseOptional`: tiene que coincidir
        # con lo que pone la configuración principal (`sign_check: "Required"` y
        # `sign_option: "TrustAll"` en `archconfig.rs`). Con `DatabaseOptional`,
        # este respaldo rechazaría la misma clave de `vasakos-keyring` que el
        # camino normal acepta, y los paquetes no se podrían verificar.
        archivo.write(
            "\n# Agregado por el instalador de VasakOS.\n"
            "[vasakos]\n"
            "SigLevel = Required TrustAll\n"
            "Include = /etc/pacman.d/vasakos-mirrorlist\n"
        )


def _entrecomillar(valor):
    """Entrecomilla para pasar por `arch_chroot`, que va a un shell.

    Comillas simples y los `'` internos escapados como `'\\''`. Sin esto, un
    nombre completo con un apóstrofo —«O'Connor», que no es raro— cerraría la
    comilla y el resto del nombre se ejecutaría como comando.
    """
    return "'" + valor.replace("'", "'\\''") + "'"


# ── El punto de entrada ─────────────────────────────────────────────────────
#
# archinstall no llama a las funciones del módulo. Importa el archivo, busca una
# clase llamada `Plugin`, la instancia, y guarda **el objeto**:
#
#     plugins[namespace] = sys.modules[namespace].Plugin()
#
# y después cada gancho lo invoca sobre ese objeto:
#
#     for plugin in plugins.values():
#         if hasattr(plugin, "on_install"):
#             plugin.on_install(self)
#
# Sin esta clase, `load_plugin` avisa «missing a valid entry-point», la
# instalación sigue como si no hubiera plugin, y **ningún gancho corre**: sin
# progreso en la interfaz, sin limpieza del medio live, sin verificar el
# repositorio. Nada de eso falla de forma visible, que es lo peor que podía
# pasar.
#
# Los métodos no hacen el trabajo, delegan. Las funciones de arriba son las que
# están probadas y las que se pueden llamar sin archinstall instalado.
#
# Las firmas son las de los sitios donde archinstall llama, no las que uno
# supondría. `on_user_create` es el caso que engaña: se invoca
# `plugin.on_user_create(self, user)` —dos argumentos, la instalación y el
# usuario—, y no sólo el usuario.
class Plugin:
    """Lo que archinstall instancia para hablar con nosotros."""

    def on_mirrors(self, mirrors=None):
        return on_mirrors(mirrors)

    def on_genfstab(self, installation=None):
        # Sin `return`: ver el porqué en `on_genfstab`.
        on_genfstab(installation)

    def on_mkinitcpio(self, installation=None):
        return on_mkinitcpio(installation)

    def on_pacstrap(self, packages=None):
        # Sin `return`: el retorno reemplaza la lista de paquetes. Ver
        # `on_pacstrap`.
        on_pacstrap(packages)

    def on_add_bootloader(self, installation=None):
        return on_add_bootloader(installation)

    # `_installation` con guion bajo: archinstall lo pasa —este gancho recibe dos
    # argumentos— y acá no se usa. El nombre lo deja dicho y calla a ARG002.
    def on_user_create(self, _installation=None, user=None):
        return on_user_create(user)

    def on_user_created(self, installation=None, user=None):
        return on_user_created(installation, user)

    def on_service(self, service=None):
        return on_service(service)

    def on_timezone(self, timezone=None):
        return on_timezone(timezone)
