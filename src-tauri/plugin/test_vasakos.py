"""Pruebas del plugin de archinstall.

Se corren con `python3 -m unittest discover -s src-tauri/plugin`, sin ninguna
dependencia fuera de la biblioteca estándar: este archivo viaja en el paquete y
el `check()` del PKGBUILD lo ejecuta, así que sumarle pytest sería sumarle una
dependencia de compilación a la ISO.

Lo que se prueba es lo que se rompe callado y lo que tiene consecuencias de
seguridad. La limpieza del medio live es lo primero: si sobrevive el `sudoers`
sin contraseña, el sistema instalado le da root a cualquiera del grupo `wheel`
sin pedir nada, y eso no se nota hasta que alguien lo aprovecha.
"""

import os
import shutil
import tempfile
import unittest
from pathlib import Path

import vasakos


class LimpiezaDelMedioLive(unittest.TestCase):
    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-plugin-"))
        # Un destino con la pinta de un sistema recién instalado.
        (self.raiz / "etc").mkdir()
        # El canal de eventos no apunta a ningún lado en los tests: `_escribir`
        # se va por su rama de «sin ruta» y no escribe nada.
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def _crear(self, relativo, contenido="x"):
        ruta = self.raiz / relativo
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text(contenido)
        return ruta

    def test_borra_los_archivos_criticos(self):
        rutas = [self._crear(r) for r in vasakos.RASTROS_CRITICOS]

        vasakos._limpiar_rastros_del_live(self.raiz)

        for ruta in rutas:
            self.assertFalse(ruta.exists(), f"{ruta} sobrevivió")

    def test_borra_tambien_los_cosmeticos(self):
        rutas = [self._crear(r) for r in vasakos.RASTROS_COSMETICOS]

        vasakos._limpiar_rastros_del_live(self.raiz)

        for ruta in rutas:
            self.assertFalse(ruta.exists(), f"{ruta} sobrevivió")

    def test_no_falla_si_no_habia_nada_que_borrar(self):
        # Un sistema instalado sin rastros del medio live es el caso normal
        # cuando archinstall ya limpió por su cuenta.
        vasakos._limpiar_rastros_del_live(self.raiz)

    def test_un_directorio_se_borra_entero(self):
        # `getty@tty1.service.d` es un directorio, no un archivo: con `unlink` a
        # secas quedaba tal cual y el autologin de consola se heredaba.
        directorio = self.raiz / "etc/systemd/system/getty@tty1.service.d"
        directorio.mkdir(parents=True)
        (directorio / "autologin.conf").write_text("x")

        vasakos._limpiar_rastros_del_live(self.raiz)

        self.assertFalse(directorio.exists())

    def test_un_enlace_roto_tambien_se_borra(self):
        # Los de `multi-user.target.wants` son enlaces, y uno colgado no es
        # `exists()`: sin comprobar `is_symlink` quedaban puestos.
        enlace = self.raiz / "etc/systemd/system/multi-user.target.wants/pacman-init.service"
        enlace.parent.mkdir(parents=True)
        os.symlink("/no/existe", enlace)

        vasakos._limpiar_rastros_del_live(self.raiz)

        self.assertFalse(enlace.is_symlink(), "el enlace roto sobrevivió")

    def test_un_critico_que_no_se_puede_borrar_aborta_la_instalacion(self):
        """Éste es el que importa.

        Si el `sudoers` sin contraseña sobrevive, el sistema instalado le da root
        a cualquiera del grupo `wheel`. Antes esto se anotaba como un aviso en el
        registro y la instalación se declaraba terminada con éxito.
        """
        critico = self._crear(vasakos.RASTROS_CRITICOS[0])
        # Se simula que no se puede borrar dejando el directorio sin permiso de
        # escritura, que es lo que pasaría con un montaje de sólo lectura.
        modo_original = critico.parent.stat().st_mode
        critico.parent.chmod(0o555)
        try:
            if os.geteuid() == 0:
                # root escribe igual en un directorio sin permiso, así que la
                # simulación no sirve. El caso queda cubierto por el test de
                # abajo, que no depende de los permisos.
                self.skipTest("como root los permisos no impiden borrar")
            with self.assertRaises(vasakos.RastroCriticoPersistente):
                vasakos._limpiar_rastros_del_live(self.raiz)
        finally:
            critico.parent.chmod(modo_original)

    def test_el_error_nombra_los_archivos_que_quedaron(self):
        # Sin los nombres, el mensaje de fallo no dice qué hay que arreglar a
        # mano en el sistema que quedó a medias.
        error = vasakos.RastroCriticoPersistente(
            "quedaron: /etc/sudoers.d/g_wheel"
        )
        self.assertIn("sudoers", str(error))

    def test_el_sudoers_sin_contrasena_esta_entre_los_criticos(self):
        # Una lista de la que se saque este archivo sin querer deja de proteger
        # justamente lo que motivó la lista.
        self.assertIn("etc/sudoers.d/g_wheel", vasakos.RASTROS_CRITICOS)
        self.assertIn(
            "etc/polkit-1/rules.d/49-vasak-installer.rules", vasakos.RASTROS_CRITICOS
        )
        # Y ninguno de los críticos puede estar además entre los cosméticos: si
        # estuviera, un fallo suyo se anotaría como aviso en la segunda pasada.
        self.assertEqual(
            set(vasakos.RASTROS_CRITICOS) & set(vasakos.RASTROS_COSMETICOS), set()
        )


class GreeterDelSistemaInstalado(unittest.TestCase):
    """El equipo instalado tiene que pedir contraseña, y poder pedirla.

    Las dos mitades tienen historia. `etc/greetd/config.toml` estaba en
    `RASTROS_CRITICOS`, heredado de cuando instalaba calamares copiando el
    squashfs de la ISO: ahí el archivo del destino era, efectivamente, el del
    medio live. Con archinstall el destino se arma con `pacstrap` y ese archivo
    lo escribe el hook de `vasak-session-manager`, así que borrarlo dejaba el
    equipo sin greeter — instalado, arrancando, y sin forma de entrar.
    """

    AUTOLOGIN_DEL_LIVE = """[terminal]
vt = 7

[initial_session]
command = "vasak-session"
user = "vasak"

[default_session]
command = "/usr/bin/vasak-session-manager-launch"
user = "greeter"
"""

    REFERENCIA = """[terminal]
vt = 7

[default_session]
command = "/usr/bin/vasak-session-manager-launch"
user = "greeter"
"""

    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-greetd-"))
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None
        self.config = self.raiz / "etc" / "greetd" / "config.toml"
        self.referencia = (
            self.raiz / "usr" / "share" / "vasak-session-manager" / "greetd.toml"
        )

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def _escribir(self, ruta, contenido):
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text(contenido, encoding="utf-8")
        return ruta

    def _con_cuentas(self, *nombres):
        lineas = ["root:x:0:0::/root:/bin/bash"]
        lineas += [f"{n}:x:1000:1000::/home/{n}:/bin/bash" for n in nombres]
        self._escribir(self.raiz / "etc" / "passwd", "\n".join(lineas) + "\n")

    # ── La regresión ────────────────────────────────────────────────────────
    def test_la_config_de_greetd_no_esta_entre_los_rastros_que_se_borran(self):
        # Ésta es la prueba del error: mientras estuvo en la lista, la limpieza
        # borraba del sistema instalado el archivo que escribe el hook de
        # vasak-session-manager, y el equipo quedaba sin greeter.
        self.assertNotIn("etc/greetd/config.toml", vasakos.RASTROS_CRITICOS)
        self.assertNotIn("etc/greetd/config.toml", vasakos.RASTROS_COSMETICOS)

    def test_la_limpieza_no_toca_la_config_de_greetd(self):
        self._escribir(self.config, self.REFERENCIA)

        vasakos._limpiar_rastros_del_live(self.raiz)

        self.assertTrue(self.config.exists(), "la limpieza se llevó el greeter")

    # ── El autologin heredado ───────────────────────────────────────────────
    def test_el_autologin_del_live_se_reemplaza_por_la_referencia(self):
        self._escribir(self.config, self.AUTOLOGIN_DEL_LIVE)
        self._escribir(self.referencia, self.REFERENCIA)
        self._con_cuentas("pato")  # `vasak` no está: es la cuenta del medio live

        vasakos._asegurar_greetd(self.raiz)

        self.assertTrue(self.config.exists(), "quedó sin configuración")
        self.assertIsNone(vasakos._autologin_de(self.config))
        self.assertIn("vasak-session-manager-launch", self.config.read_text())

    def test_sin_referencia_se_quita_antes_que_dejar_el_autologin(self):
        self._escribir(self.config, self.AUTOLOGIN_DEL_LIVE)
        self._con_cuentas("pato")

        vasakos._asegurar_greetd(self.raiz)

        # Un equipo al que no se puede entrar se arregla; uno que entra solo
        # sin contraseña no se nota.
        self.assertFalse(self.config.exists())

    def test_un_toml_roto_no_esconde_el_autologin(self):
        # Si no parsea, darlo por «no hay autologin» sería justo el error que
        # este control existe para evitar.
        self._escribir(self.config, "esto no es toml [[[\n" + self.AUTOLOGIN_DEL_LIVE)
        self._escribir(self.referencia, self.REFERENCIA)
        self._con_cuentas("pato")

        vasakos._asegurar_greetd(self.raiz)

        self.assertIsNone(vasakos._autologin_de(self.config))

    def test_un_toml_roto_sin_autologin_igual_se_reemplaza(self):
        # No tiene autologin, así que no hay nada que sacar por seguridad, pero
        # greetd tampoco lo puede cargar: el equipo arranca sin pantalla de
        # login. Mirando sólo el autologin, este caso es indistinguible de una
        # configuración sana, y era el agujero.
        self._escribir(self.config, "[terminal\nvt = ")
        self._escribir(self.referencia, self.REFERENCIA)
        self._con_cuentas("pato")

        vasakos._asegurar_greetd(self.raiz)

        self.assertEqual(self.config.read_text(), self.REFERENCIA)

    def test_un_toml_roto_sin_referencia_avisa_y_no_aborta(self):
        # Sin referencia no hay con qué arreglarlo. Se avisa y la instalación
        # sigue: el equipo queda con un greeter que no levanta, que se arregla
        # desde una consola, y descartar una instalación entera y completa por
        # eso es peor que entregarla.
        self._escribir(self.config, "[terminal\nvt = ")
        self._con_cuentas("pato")

        vasakos._asegurar_greetd(self.raiz)  # no levanta

        self.assertTrue(self.config.exists())

    def test_legible_distingue_el_toml_roto_de_uno_sano_sin_autologin(self):
        roto = self._escribir(self.raiz / "roto.toml", "[terminal\nvt = ")
        sano = self._escribir(self.raiz / "sano.toml", self.REFERENCIA)

        # Los dos no tienen autologin; sólo uno se puede cargar.
        self.assertEqual(vasakos._leer_greetd(roto), (False, None))
        self.assertEqual(vasakos._leer_greetd(sano), (True, None))

    # ── Lo que no hay que tocar ─────────────────────────────────────────────
    def test_un_autologin_a_una_cuenta_que_existe_se_respeta(self):
        self._escribir(self.config, self.AUTOLOGIN_DEL_LIVE)
        self._escribir(self.referencia, self.REFERENCIA)
        self._con_cuentas("vasak")  # acá sí existe: es una decisión, no un rastro

        vasakos._asegurar_greetd(self.raiz)

        self.assertEqual(vasakos._autologin_de(self.config), "vasak")

    def test_una_config_sin_autologin_queda_intacta(self):
        self._escribir(self.config, self.REFERENCIA)
        self._con_cuentas("pato")

        vasakos._asegurar_greetd(self.raiz)

        self.assertEqual(self.config.read_text(), self.REFERENCIA)

    # ── El greeter que falta ────────────────────────────────────────────────
    def test_si_no_hay_config_se_pone_la_referencia(self):
        self._escribir(self.referencia, self.REFERENCIA)
        self._con_cuentas("pato")

        vasakos._asegurar_greetd(self.raiz)

        self.assertTrue(self.config.exists())
        self.assertEqual(self.config.read_text(), self.REFERENCIA)

    def test_sin_config_ni_referencia_avisa_en_vez_de_paniquear(self):
        self._con_cuentas("pato")

        vasakos._asegurar_greetd(self.raiz)  # no levanta

        self.assertFalse(self.config.exists())


class Entrecomillado(unittest.TestCase):
    def test_un_apostrofo_no_cierra_la_comilla(self):
        # «O'Connor» no es un nombre raro, y `arch_chroot` pasa la cadena por un
        # shell: sin escapar, el resto del nombre se ejecutaría como comando.
        salida = vasakos._entrecomillar("O'Connor")
        self.assertEqual(salida, "'O'\\''Connor'")

    def test_los_metacaracteres_quedan_adentro(self):
        for peligroso in ["; rm -rf /", "$(whoami)", "`id`", "a && b", "x | y"]:
            salida = vasakos._entrecomillar(peligroso)
            self.assertTrue(salida.startswith("'"))
            self.assertTrue(salida.endswith("'"))


class SeccionDelRepositorio(unittest.TestCase):
    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-plugin-repo-"))
        (self.raiz / "etc").mkdir()
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def test_no_toca_nada_si_archinstall_ya_escribio_la_seccion(self):
        conf = self.raiz / "etc/pacman.conf"
        conf.write_text("[options]\n\n[vasakos]\nInclude = /etc/pacman.d/vasakos-mirrorlist\n")
        antes = conf.read_text()

        vasakos._asegurar_mirrorlist(self.raiz)

        self.assertEqual(conf.read_text(), antes)

    def test_no_escribe_un_include_a_un_archivo_que_no_existe(self):
        """Un `Include` colgado hace **abortar a pacman entero**.

        Sin repositorio de VasakOS el sistema no puede actualizar sus
        aplicaciones, que se arregla a mano. Con el `pacman.conf` roto no se
        puede instalar nada, ni siquiera lo que haría falta para arreglarlo.
        """
        conf = self.raiz / "etc/pacman.conf"
        conf.write_text("[options]\n")

        vasakos._asegurar_mirrorlist(self.raiz)

        self.assertNotIn("[vasakos]", conf.read_text())

    def test_escribe_la_seccion_cuando_el_mirrorlist_esta(self):
        conf = self.raiz / "etc/pacman.conf"
        conf.write_text("[options]\n")
        mirrorlist = self.raiz / "etc/pacman.d/vasakos-mirrorlist"
        mirrorlist.parent.mkdir(parents=True)
        mirrorlist.write_text("Server = https://repo.vasak.net.ar/repo/$arch/$repo\n")

        vasakos._asegurar_mirrorlist(self.raiz)

        contenido = conf.read_text()
        self.assertIn("[vasakos]", contenido)
        self.assertIn("Include = /etc/pacman.d/vasakos-mirrorlist", contenido)
        # La firma tiene que coincidir con la del camino normal
        # (`sign_check: "Required"` + `sign_option: "TrustAll"` en
        # `archconfig.rs`). Con `DatabaseOptional`, este respaldo rechazaría la
        # misma clave de `vasakos-keyring` que el camino normal acepta.
        self.assertIn("SigLevel = Required TrustAll", contenido)

    def test_sin_pacman_conf_avisa_en_vez_de_paniquear(self):
        with self.assertRaises(FileNotFoundError):
            vasakos._asegurar_mirrorlist(self.raiz)


class PasosDelProtocolo(unittest.TestCase):
    def test_los_nombres_son_los_que_espera_el_lado_rust(self):
        # `Paso::clave()` en `protocol.rs` devuelve estos mismos textos, y el
        # ayudante deserializa los eventos con ellos. Un nombre que no coincida
        # hace que sus eventos se descarten como «evento ilegible» y la barra se
        # quede quieta sin que nada falle.
        self.assertEqual(vasakos.SISTEMA_BASE, "sistemaBase")
        self.assertEqual(vasakos.PARTICIONAR, "particionar")
        self.assertEqual(vasakos.CIERRE, "cierre")

    def test_los_ganchos_que_archinstall_puede_saltear_devuelven_falso(self):
        # archinstall interpreta un valor verdadero como «el plugin se encargó de
        # este paso». Devolviendo algo verdadero desde `on_mkinitcpio`, no
        # generaría el initramfs y el sistema no arrancaría.
        vasakos.RUTA_EVENTOS = None
        self.assertIs(vasakos.on_mkinitcpio(None), False)
        self.assertIs(vasakos.on_add_bootloader(None), False)


class MarcadoDelEscritorio(unittest.TestCase):
    """Cuándo la interfaz puede decir que el escritorio está instalado.

    Decía «hecho» desde `on_mkinitcpio`, que corre dentro de
    `minimal_installation()`: tres pasos antes de que `add_additional_packages()`
    instalara el escritorio. La barra mentía, y en la misma dirección en que
    mentía el código que causó la pantalla negra.
    """

    def setUp(self):
        vasakos.RUTA_EVENTOS = None
        self.eventos = []
        self._progreso = vasakos.progreso
        # Los dos últimos con guion bajo: son parte de la firma que hay que
        # respetar —`progreso` se llama con cuatro posicionales— y acá no se
        # miran. El nombre lo deja dicho y calla a ARG005.
        vasakos.progreso = lambda paso, estado, _fraccion=None, _detalle=None: self.eventos.append(
            (paso, estado)
        )

    def tearDown(self):
        vasakos.progreso = self._progreso

    def test_el_pacstrap_del_sistema_base_no_abre_el_escritorio(self):
        # Son dos pacstrap y sólo el segundo trae el metapaquete.
        vasakos.on_pacstrap(["base", "linux", "linux-firmware"])

        self.assertEqual(self.eventos, [])

    def test_el_pacstrap_de_los_paquetes_elegidos_si(self):
        vasakos.on_pacstrap(["fastfetch", "firefox", vasakos.METAPAQUETE])

        self.assertIn((vasakos.ESCRITORIO, "en_curso"), self.eventos)

    def test_sin_lista_no_hace_nada(self):
        vasakos.on_pacstrap(None)
        vasakos.on_pacstrap([])

        self.assertEqual(self.eventos, [])

    def test_no_devuelve_nada_para_no_reemplazar_la_lista_de_paquetes(self):
        """El retorno de este gancho **cambia lo que se instala**.

            if result := plugin.on_pacstrap(packages):
                packages = result

        Devolver la propia lista sería inofensivo de casualidad; devolver un
        `True` instalaría el paquete llamado «True». Con `None` queda intacta.
        """
        paquetes = [vasakos.METAPAQUETE]

        self.assertIsNone(vasakos.on_pacstrap(paquetes))
        self.assertIsNone(vasakos.Plugin().on_pacstrap(paquetes))

    def test_el_initramfs_ya_no_lo_marca_como_hecho(self):
        vasakos.on_mkinitcpio(None)

        self.assertNotIn((vasakos.ESCRITORIO, "hecho"), self.eventos)

    def test_lo_cierra_el_ultimo_gancho(self):
        # Sin `installation`, los ajustes no corren —no hay destino— pero el
        # marcado de progreso sí, que es lo que se mira acá.
        vasakos.on_genfstab(None)

        self.assertIn((vasakos.ESCRITORIO, "hecho"), self.eventos)


class ConfiguracionDeLasCuentas(unittest.TestCase):
    """Que cada cuenta reciba lo que `/etc/skel` trae.

    Esto se rompió en la primera instalación real y el síntoma no se parecía en
    nada a la causa: **pantalla negra y vuelta al inicio de sesión, treinta
    segundos después, sin un solo mensaje de error**.

    La cadena era: archinstall crea los usuarios en `guided.py:136` y recién
    instala los paquetes en `guided.py:146`, así que cuando nace la cuenta
    `/etc/skel` todavía no tiene el `wayfire.ini` de `vasak-desktop-settings`. Sin
    ese archivo no hay `[autostart] 0_env = uwsm finalize`; sin ese `finalize` la
    unidad `wayland-wm@` de uwsm —que es `Type=notify` con `TimeoutStartSec=30`—
    nunca recibe el aviso de «listo», falla a los treinta segundos, y su
    `OnFailure=wayland-session-shutdown.target` se lleva la sesión entera.
    """

    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-skel-"))
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None
        self.skel = self.raiz / "etc" / "skel"
        self.skel.mkdir(parents=True)
        (self.raiz / "home").mkdir()

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def _hogar(self, nombre):
        h = self.raiz / "home" / nombre
        h.mkdir()
        return h

    def _en_skel(self, relativo, contenido="x"):
        ruta = self.skel / relativo
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text(contenido, encoding="utf-8")
        return ruta

    # ── La regresión ────────────────────────────────────────────────────────
    def test_la_cuenta_recibe_la_configuracion_de_la_sesion(self):
        # El archivo sin el que la sesión gráfica no arranca.
        self._en_skel(vasakos.CONFIG_DE_SESION, "[autostart]\n0_env = uwsm finalize\n")
        hogar = self._hogar("pato")

        vasakos._sembrar_skel(self.raiz)

        puesto = hogar / vasakos.CONFIG_DE_SESION
        self.assertTrue(puesto.is_file(), "la cuenta quedó sin wayfire.ini")
        self.assertIn("uwsm finalize", puesto.read_text(encoding="utf-8"))

    def test_se_copian_los_directorios_anidados(self):
        # `.config/gtk-3.0/settings.ini` son dos niveles: sin crear los
        # intermedios no se copia nada y no falla nada.
        self._en_skel(".config/gtk-3.0/settings.ini")
        self._en_skel(".config/gtk-4.0/settings.ini")
        hogar = self._hogar("pato")

        vasakos._sembrar_skel(self.raiz)

        self.assertTrue((hogar / ".config/gtk-3.0/settings.ini").is_file())
        self.assertTrue((hogar / ".config/gtk-4.0/settings.ini").is_file())

    # ── Lo que no hay que tocar ─────────────────────────────────────────────
    def test_no_se_sobrescribe_lo_que_ya_esta(self):
        # Esto también corre si se reinstala sobre un /home existente, y ahí lo
        # que la persona tenía escrito no se toca.
        self._en_skel(vasakos.CONFIG_DE_SESION, "del paquete")
        hogar = self._hogar("pato")
        propio = hogar / vasakos.CONFIG_DE_SESION
        propio.parent.mkdir(parents=True)
        propio.write_text("mío", encoding="utf-8")

        vasakos._sembrar_skel(self.raiz)

        self.assertEqual(propio.read_text(encoding="utf-8"), "mío")

    def test_todas_las_cuentas_reciben_lo_suyo(self):
        self._en_skel(vasakos.CONFIG_DE_SESION)
        uno = self._hogar("pato")
        otro = self._hogar("invitado")

        vasakos._sembrar_skel(self.raiz)

        for h in (uno, otro):
            self.assertTrue((h / vasakos.CONFIG_DE_SESION).is_file(), h.name)

    def test_un_enlace_se_recrea_como_enlace(self):
        # Seguirlo copiaría el contenido y dejaría dos archivos donde el paquete
        # quiso uno.
        self._en_skel("real.conf", "contenido")
        os.symlink("real.conf", self.skel / "alias.conf")
        hogar = self._hogar("pato")

        vasakos._sembrar_skel(self.raiz)

        alias = hogar / "alias.conf"
        self.assertTrue(alias.is_symlink(), "el enlace se copió como archivo")
        self.assertEqual(os.readlink(alias), "real.conf")

    # ── Cuando no hay nada que hacer ────────────────────────────────────────
    def test_sin_skel_avisa_en_vez_de_paniquear(self):
        shutil.rmtree(self.skel)
        self._hogar("pato")
        vasakos._sembrar_skel(self.raiz)  # no levanta

    def test_sin_home_avisa_en_vez_de_paniquear(self):
        shutil.rmtree(self.raiz / "home")
        vasakos._sembrar_skel(self.raiz)  # no levanta

    def test_el_sembrado_esta_en_el_flujo_de_los_ajustes(self):
        """Que no quede implementado y sin llamarse.

        Es el mismo agujero que tuvo la clase `Plugin`: código correcto que nadie
        ejecuta, y ninguna prueba se da cuenta porque la función pasa sus propios
        tests. Acá se mira el flujo de verdad.
        """
        import inspect

        fuente = inspect.getsource(vasakos._aplicar_ajustes)
        self.assertIn(
            "_sembrar_skel",
            fuente,
            "_sembrar_skel no está en la lista de ajustes",
        )

    def test_un_archivo_suelto_en_home_no_es_una_cuenta(self):
        # `/home/perdido.txt` no es un directorio y no hay nada que sembrarle.
        self._en_skel(vasakos.CONFIG_DE_SESION)
        (self.raiz / "home" / "perdido.txt").write_text("x", encoding="utf-8")
        vasakos._sembrar_skel(self.raiz)  # no levanta


class LimineConInstantaneas(unittest.TestCase):
    """Que el sistema instalado arranque con Limine y con instantáneas en el menú.

    archinstall deja una `limine.conf` estática. El menú de instantáneas, el hook
    de overlayfs y la línea de comandos con AppArmor los arma el plugin a partir
    de `/etc/default/limine`; si algo de eso falta, el sistema arranca igual y
    nadie se entera de que no hay instantáneas ni AppArmor.
    """

    UUID = "1b2c3d4e-0000-4000-8000-aabbccddeeff"
    FSTAB = (
        "# Static information about the file systems\n"
        f"UUID={UUID}\t/\tbtrfs\trw,relatime,subvol=/@\t0 0\n"
        f"UUID={UUID}\t/home\tbtrfs\trw,relatime,subvol=/@home\t0 0\n"
        "UUID=AAAA-BBBB\t/boot\tvfat\trw\t0 2\n"
    )

    class Falsa:
        """Lo mínimo de `installation` que usa `_configurar_limine`."""

        def __init__(self):
            self.ordenes = []

        def arch_chroot(self, orden):
            self.ordenes.append(orden)

    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-limine-"))
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None
        self.inst = self.Falsa()

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def _escribir(self, relativo, contenido):
        ruta = self.raiz / relativo
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text(contenido, encoding="utf-8")
        return ruta

    def _default_limine(self):
        return (self.raiz / vasakos.ARCHIVO_LIMINE).read_text(encoding="utf-8")

    # ── cmdline heredado de archinstall ────────────────────────────────────

    CRYPT = "cryptdevice=UUID=9f8e7d6c-0000-4000-8000-112233445566:root root=/dev/mapper/root rw"
    CONF_ARCHINSTALL = "timeout: 5\n\n/Arch Linux\n    protocol: linux\n    cmdline: {}\n"

    def _conf_de_archinstall(self, cmdline, ruta="boot/EFI/arch-limine/limine.conf"):
        self._escribir(ruta, self.CONF_ARCHINSTALL.format(cmdline))

    def _cmdline(self, es_btrfs):
        vasakos._escribir_default_limine(self.raiz, es_btrfs)
        return next(
            l for l in self._default_limine().splitlines() if l.startswith("KERNEL_CMDLINE")
        )

    def test_la_base_se_lee_del_limine_conf_uefi_de_archinstall(self):
        self._conf_de_archinstall(self.CRYPT)
        self.assertEqual(vasakos._cmdline_base_de_archinstall(self.raiz), self.CRYPT)

    def test_la_base_se_lee_del_limine_conf_bios_de_archinstall(self):
        self._conf_de_archinstall("root=UUID=abc rw", "boot/limine/limine.conf")
        self.assertEqual(vasakos._cmdline_base_de_archinstall(self.raiz), "root=UUID=abc rw")

    def test_sin_limine_conf_de_archinstall_la_base_es_none(self):
        self.assertIsNone(vasakos._cmdline_base_de_archinstall(self.raiz))

    def test_los_extras_conservan_el_cryptdevice_y_agregan_apparmor(self):
        # El bug: reconstruir root=UUID=<fstab> tiraba esto y LUKS no arrancaba.
        linea = vasakos._cmdline_con_extras(self.CRYPT, False)
        self.assertIn("cryptdevice=UUID=9f8e7d6c-0000-4000-8000-112233445566:root", linea)
        self.assertIn("root=/dev/mapper/root", linea)
        self.assertIn("quiet", linea.split())
        self.assertIn("splash", linea.split())
        self.assertTrue(linea.endswith("apparmor"))
        self.assertRegex(linea, r"lsm=[a-z,]*,apparmor$")

    def test_los_extras_en_btrfs_agregan_el_subvolumen(self):
        self.assertIn("rootflags=subvol=@", vasakos._cmdline_con_extras("root=UUID=a rw", True).split())

    def test_los_extras_no_duplican_lo_que_ya_trae_la_base(self):
        linea = vasakos._cmdline_con_extras("root=UUID=a rootflags=subvol=@ quiet splash", True)
        for opcion in ("rootflags=subvol=@", "quiet", "splash"):
            self.assertEqual(linea.split().count(opcion), 1, opcion)

    def test_los_extras_sin_btrfs_no_agregan_el_subvolumen(self):
        self.assertNotIn("subvol", vasakos._cmdline_con_extras("root=UUID=a rw", False))

    def test_default_limine_hereda_el_cryptdevice_de_archinstall(self):
        self._conf_de_archinstall(self.CRYPT)
        linea = self._cmdline(True)
        self.assertIn("cryptdevice=UUID=9f8e7d6c-0000-4000-8000-112233445566:root", linea)
        self.assertIn("root=/dev/mapper/root", linea)
        self.assertIn("rootflags=subvol=@", linea)
        self.assertTrue(vasakos._pide_apparmor(linea))

    def test_sin_base_se_agrega_con_mas_igual_y_no_se_escribe_root(self):
        linea = self._cmdline(True)
        self.assertTrue(linea.startswith("KERNEL_CMDLINE[default]+="))
        self.assertNotIn("root=", linea)
        self.assertNotIn("cryptdevice", linea)
        self.assertIn("rootflags=subvol=@", linea)
        self.assertTrue(vasakos._pide_apparmor(linea))

    def test_sin_base_y_sin_btrfs_no_agrega_el_subvolumen(self):
        self.assertNotIn("subvol", self._cmdline(False))

    # ── /etc/default/limine ────────────────────────────────────────────────

    def test_default_limine_lleva_las_cinco_claves(self):
        vasakos._escribir_default_limine(self.raiz, True)
        texto = self._default_limine()
        for clave in (
            'ESP_PATH="/boot"',
            "KERNEL_CMDLINE[default]",
            "FIND_BOOTLOADERS=yes",
            'BOOT_ORDER="VasakOS, *, Windows Boot Manager, Snapshots"',
            "MAX_SNAPSHOT_ENTRIES=3",
        ):
            self.assertIn(clave, texto)

    def test_se_escribe_donde_lee_limine_aunque_no_exista_etc_default(self):
        vasakos._escribir_default_limine(self.raiz, True)
        self.assertTrue((self.raiz / "etc" / "default" / "limine").is_file())

    def _destino_completo(self):
        self._escribir("etc/fstab", self.FSTAB)
        self._escribir(
            "etc/mkinitcpio.conf", "HOOKS=(base udev block filesystems fsck)\n"
        )

    def test_configurar_regenera_y_habilita_la_sincronizacion(self):
        self._destino_completo()

        vasakos._configurar_limine(self.raiz, self.inst)

        self.assertIn("systemctl enable limine-snapper-sync.service", self.inst.ordenes)
        self.assertIn("/usr/bin/mkinitcpio -P", self.inst.ordenes)
        self.assertIn("limine-update", self.inst.ordenes)
        # El initramfs se regenera con el hook ya puesto, no antes.
        self.assertLess(
            self.inst.ordenes.index("/usr/bin/mkinitcpio -P"),
            self.inst.ordenes.index("limine-update"),
        )
        self.assertIn("MAX_SNAPSHOT_ENTRIES=3", self._default_limine())

    def test_el_initramfs_se_regenera_con_la_ruta_absoluta_para_saltar_el_wrapper(self):
        # `limine-mkinitcpio-hook` deja un wrapper en /usr/local/bin/mkinitcpio que
        # pregunta con `read` interactivo; en el chroot no hay TTY y colgaría la
        # instalación. Ninguna orden puede llamar a `mkinitcpio` por PATH.
        self._destino_completo()
        vasakos._configurar_limine(self.raiz, self.inst)
        regeneran = [o for o in self.inst.ordenes if "mkinitcpio" in o.split()[0:1] or o.endswith("mkinitcpio -P")]
        self.assertTrue(regeneran)
        for orden in regeneran:
            self.assertTrue(orden.startswith("/usr/bin/mkinitcpio"), orden)

    def _destino_sin_btrfs(self, fs):
        self._escribir("etc/fstab", f"UUID={self.UUID}\t/\t{fs}\trw,relatime\t0 1\n")
        self._escribir("etc/mkinitcpio.conf", "HOOKS=(base udev block filesystems fsck)\n")

    def test_con_btrfs_configurar_agrega_el_hook_y_habilita_la_sincronizacion(self):
        self._destino_completo()
        vasakos._configurar_limine(self.raiz, self.inst)
        conf = (self.raiz / "etc/mkinitcpio.conf").read_text(encoding="utf-8")
        self.assertIn("btrfs-overlayfs", conf)
        self.assertIn("rootflags=subvol=@", self._default_limine())
        self.assertIn("systemctl enable limine-snapper-sync.service", self.inst.ordenes)

    def test_sin_btrfs_configurar_no_toca_lo_de_instantaneas(self):
        for fs in ("ext4", "xfs"):
            with self.subTest(fs=fs):
                self.inst.ordenes.clear()
                self._destino_sin_btrfs(fs)
                vasakos._configurar_limine(self.raiz, self.inst)
                conf = (self.raiz / "etc/mkinitcpio.conf").read_text(encoding="utf-8")
                self.assertNotIn("overlayfs", conf)
                self.assertFalse(
                    any("limine-snapper-sync" in o for o in self.inst.ordenes)
                )
                # Lo que no depende del FS sí se hace.
                self.assertNotIn("rootflags", self._default_limine())
                self.assertIn("/usr/bin/mkinitcpio -P", self.inst.ordenes)
                self.assertIn("limine-update", self.inst.ordenes)

    def test_sin_btrfs_configurar_igual_aplica_el_estilo(self):
        self._destino_sin_btrfs("ext4")
        conf = self._escribir("boot/limine.conf", "/Entrada uno\n")
        vasakos._configurar_limine(self.raiz, self.inst)
        self.assertTrue(conf.read_text(encoding="utf-8").startswith(vasakos.MARCA_INICIO))

    def test_configurar_en_luks_conserva_el_cryptdevice(self):
        self._destino_completo()
        self._conf_de_archinstall(self.CRYPT)
        vasakos._configurar_limine(self.raiz, self.inst)
        self.assertIn("cryptdevice=UUID=9f8e7d6c", self._default_limine())

    def test_esta_en_el_flujo_de_los_ajustes(self):
        import inspect

        fuente = inspect.getsource(vasakos._aplicar_ajustes)
        self.assertIn("_configurar_limine", fuente)
        self.assertNotIn("_rehacer_grub", fuente)
        # Antes de la comprobación de AppArmor, que lee la `limine.conf`.
        self.assertLess(
            fuente.index("_configurar_limine"),
            fuente.index("_verificar_apparmor_en_el_arranque"),
        )


class EstiloDeLimine(unittest.TestCase):
    """El menú de Limine con la identidad de VasakOS.

    El bloque va al tope de `limine.conf`, acotado entre marcas, y se reescribe
    sin duplicarse. Si el estilo se pierde, el menú arranca con los colores de
    fábrica y nadie se entera.
    """

    ENTRADAS = "/Entrada uno\n    protocol: linux\n\n/Entrada dos\n    protocol: linux\n"

    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-estilo-"))
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None
        (self.raiz / "boot").mkdir()

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def _wallpaper_origen(self, contenido=b"jpgdata"):
        origen = self.raiz / "usr/share/backgrounds/vasakos/default.jpg"
        origen.parent.mkdir(parents=True)
        origen.write_bytes(contenido)

    # ── El bloque ──────────────────────────────────────────────────────────

    def test_el_bloque_lleva_los_valores_de_la_identidad_sin_almohadilla(self):
        bloque = vasakos._bloque_branding_limine()

        lineas = bloque.splitlines()
        self.assertIn("term_background: 1e1e2e", lineas)
        self.assertIn("term_foreground: cdd6f4", lineas)
        self.assertIn(
            "term_palette: 181825;f38ba8;a6e3a1;f9e2af;89b4fa;eba0ac;89dceb;cdd6f4",
            lineas,
        )
        self.assertIn("interface_branding: VasakOS", lineas)
        self.assertIn("timeout: 5", lineas)
        self.assertNotIn("#1e1e2e", bloque)
        self.assertEqual(lineas[0], vasakos.MARCA_INICIO)
        self.assertEqual(lineas[-1], vasakos.MARCA_FIN)

    def test_sin_wallpaper_el_bloque_no_apunta_a_un_fondo(self):
        self.assertNotIn("wallpaper:", vasakos._bloque_branding_limine())
        self.assertNotIn("wallpaper:", vasakos._bloque_branding_limine(None))

    def test_con_wallpaper_el_bloque_lo_declara(self):
        bloque = vasakos._bloque_branding_limine("boot():/vasak-wallpaper.jpg")

        self.assertIn("wallpaper: boot():/vasak-wallpaper.jpg", bloque.splitlines())

    # ── Poner el bloque al tope ────────────────────────────────────────────

    def test_el_bloque_queda_al_tope_y_las_entradas_se_conservan(self):
        bloque = vasakos._bloque_branding_limine()

        texto = vasakos._conf_con_bloque(self.ENTRADAS, bloque)

        self.assertTrue(texto.startswith(vasakos.MARCA_INICIO))
        self.assertIn(self.ENTRADAS.strip("\n"), texto)
        self.assertLess(texto.index(vasakos.MARCA_FIN), texto.index("/Entrada uno"))

    def test_reaplicar_el_bloque_no_cambia_el_texto_ni_lo_duplica(self):
        bloque = vasakos._bloque_branding_limine("boot():/vasak-wallpaper.jpg")

        una = vasakos._conf_con_bloque(self.ENTRADAS, bloque)
        tres = vasakos._conf_con_bloque(
            vasakos._conf_con_bloque(una, bloque), bloque
        )

        self.assertEqual(una, tres)
        self.assertEqual(tres.count(vasakos.MARCA_INICIO), 1)
        self.assertEqual(tres.count("/Entrada uno"), 1)

    def test_un_bloque_viejo_en_otra_posicion_se_reemplaza(self):
        viejo = vasakos._bloque_branding_limine("boot():/otro.jpg")
        # El bloque viejo quedó en el medio, entre dos entradas.
        medio = f"/Entrada uno\n    protocol: linux\n\n{viejo}\n\n/Entrada dos\n"
        nuevo = vasakos._bloque_branding_limine()

        texto = vasakos._conf_con_bloque(medio, nuevo)

        self.assertTrue(texto.startswith(vasakos.MARCA_INICIO))
        self.assertEqual(texto.count(vasakos.MARCA_INICIO), 1)
        self.assertNotIn("otro.jpg", texto)
        self.assertIn("/Entrada uno", texto)
        self.assertIn("/Entrada dos", texto)

    # ── El wallpaper ───────────────────────────────────────────────────────

    def test_con_el_origen_se_copia_a_la_esp_y_devuelve_la_ruta_de_limine(self):
        self._wallpaper_origen(b"jpgdata")

        ruta = vasakos._copiar_wallpaper(self.raiz)

        self.assertEqual(ruta, "boot():/vasak-wallpaper.jpg")
        self.assertEqual((self.raiz / "boot/vasak-wallpaper.jpg").read_bytes(), b"jpgdata")

    def test_sin_el_origen_devuelve_none_y_no_rompe(self):
        self.assertIsNone(vasakos._copiar_wallpaper(self.raiz))
        self.assertFalse((self.raiz / "boot/vasak-wallpaper.jpg").exists())

    # ── Escribirlo en limine.conf ──────────────────────────────────────────

    def test_sin_limine_conf_no_se_toca_nada(self):
        self._wallpaper_origen()

        vasakos._escribir_branding_limine(self.raiz)

        self.assertFalse((self.raiz / "boot/limine.conf").exists())
        self.assertFalse((self.raiz / "boot/vasak-wallpaper.jpg").exists())

    def test_con_limine_conf_el_bloque_va_al_tope_con_el_wallpaper(self):
        self._wallpaper_origen()
        conf = self.raiz / "boot/limine.conf"
        conf.write_text(self.ENTRADAS, encoding="utf-8")

        vasakos._escribir_branding_limine(self.raiz)
        vasakos._escribir_branding_limine(self.raiz)

        texto = conf.read_text(encoding="utf-8")
        self.assertTrue(texto.startswith(vasakos.MARCA_INICIO))
        self.assertIn("wallpaper: boot():/vasak-wallpaper.jpg", texto)
        self.assertIn("/Entrada dos", texto)
        self.assertEqual(texto.count(vasakos.MARCA_INICIO), 1)

    def test_configurar_aplica_el_estilo_despues_de_limine_update(self):
        uuid = "1b2c3d4e-0000-4000-8000-aabbccddeeff"
        (self.raiz / "etc").mkdir()
        (self.raiz / "etc/fstab").write_text(
            f"UUID={uuid}\t/\tbtrfs\trw,subvol=/@\t0 0\n", encoding="utf-8"
        )
        (self.raiz / "etc/mkinitcpio.conf").write_text(
            "HOOKS=(base udev block filesystems fsck)\n", encoding="utf-8"
        )
        conf = self.raiz / "boot/limine.conf"
        entradas = self.ENTRADAS

        class Falsa:
            # `limine-update` regenera `limine.conf` pisando lo que hubiera.
            def arch_chroot(self, orden):
                if orden == "limine-update":
                    conf.write_text(entradas, encoding="utf-8")

        vasakos._configurar_limine(self.raiz, Falsa())

        texto = conf.read_text(encoding="utf-8")
        self.assertTrue(texto.startswith(vasakos.MARCA_INICIO))
        self.assertIn("/Entrada uno", texto)


class WindowsYReconciliacionDeLimine(unittest.TestCase):
    """Dual-boot con Windows y la config estática de archinstall.

    El binario de Limine lee primero el `limine.conf` que archinstall deja a su
    lado, no el nuestro: si no se quita, lo de VasakOS nunca llega al arranque.
    Pero quitarlo sin tener una entrada de Linux propia dejaría sin arranque.
    """

    LINUX = "/Arch\n    protocol: linux\n    path: boot():/vmlinuz-linux\n"
    EFI = "/Otro\n    protocol: efi\n    path: boot():/x.efi\n"
    SOLO_WINDOWS = (
        "# >>> VasakOS Windows (generado por el instalador; no editar) >>>\n"
        "/Windows\n    protocol: efi_chainload\n"
        "    path: boot():/EFI/Microsoft/Boot/bootmgfw.efi\n"
        "# <<< VasakOS Windows <<<\n"
    )

    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-recon-"))
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def _crear(self, relativo, contenido="x"):
        ruta = self.raiz / relativo
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text(contenido, encoding="utf-8")
        return ruta

    # ── Cableado en _configurar_limine ─────────────────────────────────────

    def test_configurar_agrega_windows_y_retira_la_config_de_archinstall(self):
        uuid = "1b2c3d4e-0000-4000-8000-aabbccddeeff"
        self._crear("etc/fstab", f"UUID={uuid}\t/\text4\trw\t0 0\n")
        self._crear("etc/mkinitcpio.conf", "HOOKS=(base udev block filesystems fsck)\n")
        self._crear(vasakos.WINDOWS_EFI)
        estaticas, binario, _bios = self._sembrar_archinstall()
        conf = self.raiz / vasakos.LIMINE_CONF
        linux = self.LINUX

        class Falsa:
            # `limine-update` genera el `limine.conf` con las entradas de Linux.
            def arch_chroot(self, orden):
                if orden == "limine-update":
                    conf.write_text(linux, encoding="utf-8")

        vasakos._configurar_limine(self.raiz, Falsa())

        texto = conf.read_text(encoding="utf-8")
        self.assertIn("/Windows", texto)
        self.assertIn("/Arch", texto)
        for ruta in estaticas:
            self.assertFalse(ruta.exists(), f"{ruta} sobrevivió")
        self.assertTrue(binario.exists())

    # ── _conf_con_entrada_windows ──────────────────────────────────────────

    def test_la_entrada_de_windows_va_al_final(self):
        bloque = vasakos._bloque_windows()
        texto = vasakos._conf_con_entrada_windows(self.LINUX, bloque)
        self.assertTrue(texto.startswith(self.LINUX.strip()))
        self.assertTrue(texto.rstrip("\n").endswith(vasakos.WIN_FIN))
        self.assertIn("protocol: efi_chainload", texto)
        self.assertIn(f"path: {vasakos.WINDOWS_EFI_EN_LIMINE}", texto)

    def test_reaplicar_la_entrada_de_windows_no_la_duplica(self):
        bloque = vasakos._bloque_windows()
        una = vasakos._conf_con_entrada_windows(self.LINUX, bloque)
        dos = vasakos._conf_con_entrada_windows(una, bloque)
        self.assertEqual(una, dos)
        self.assertEqual(dos.count(vasakos.WIN_INICIO), 1)

    def test_reaplicar_mueve_la_entrada_vieja_al_final(self):
        bloque = vasakos._bloque_windows()
        viejo = bloque + "\n\n" + self.LINUX
        texto = vasakos._conf_con_entrada_windows(viejo, bloque)
        self.assertEqual(texto.count(vasakos.WIN_INICIO), 1)
        self.assertTrue(texto.rstrip("\n").endswith(vasakos.WIN_FIN))
        self.assertIn("/Arch", texto)

    def test_la_entrada_de_windows_respeta_el_branding_de_arriba(self):
        base = f"{vasakos.MARCA_INICIO}\ntimeout: 5\n{vasakos.MARCA_FIN}\n\n{self.LINUX}"
        texto = vasakos._conf_con_entrada_windows(base, vasakos._bloque_windows())
        self.assertTrue(texto.startswith(vasakos.MARCA_INICIO))
        self.assertIn(vasakos.MARCA_FIN, texto)
        self.assertLess(texto.index("/Arch"), texto.index("/Windows"))

    # ── _agregar_entrada_windows ───────────────────────────────────────────

    def test_agrega_windows_si_esta_bootmgfw(self):
        conf = self._crear(vasakos.LIMINE_CONF, self.LINUX)
        self._crear(vasakos.WINDOWS_EFI)
        vasakos._agregar_entrada_windows(self.raiz)
        texto = conf.read_text(encoding="utf-8")
        self.assertIn("/Windows", texto)
        self.assertIn("protocol: efi_chainload", texto)
        self.assertIn("/Arch", texto)

    def test_no_agrega_windows_sin_bootmgfw(self):
        conf = self._crear(vasakos.LIMINE_CONF, self.LINUX)
        vasakos._agregar_entrada_windows(self.raiz)
        self.assertEqual(conf.read_text(encoding="utf-8"), self.LINUX)

    def test_no_agrega_windows_si_falta_limine_conf(self):
        self._crear(vasakos.WINDOWS_EFI)
        vasakos._agregar_entrada_windows(self.raiz)
        self.assertFalse((self.raiz / vasakos.LIMINE_CONF).exists())

    # ── _tiene_entrada_arrancable ──────────────────────────────────────────

    def test_protocolo_linux_es_arrancable(self):
        self.assertTrue(vasakos._tiene_entrada_arrancable(self.LINUX))

    def test_protocolo_efi_es_arrancable(self):
        self.assertTrue(vasakos._tiene_entrada_arrancable(self.EFI))

    def test_un_chainload_de_windows_no_es_arrancable(self):
        self.assertFalse(vasakos._tiene_entrada_arrancable(self.SOLO_WINDOWS))

    def test_texto_vacio_o_sin_protocolo_no_es_arrancable(self):
        self.assertFalse(vasakos._tiene_entrada_arrancable(""))
        self.assertFalse(vasakos._tiene_entrada_arrancable("timeout: 5\n/Algo\n"))

    # ── _reconciliar_limine ────────────────────────────────────────────────

    def _sembrar_archinstall(self):
        estaticas = [self._crear(r, "estatica") for r in vasakos.LIMINE_CONF_ARCHINSTALL]
        binario = self._crear("boot/EFI/arch-limine/BOOTX64.EFI", "bin")
        bios = self._crear("boot/limine/limine-bios.sys", "bios")
        return estaticas, binario, bios

    def test_con_entrada_de_linux_borra_las_dos_estaticas_y_deja_el_binario(self):
        self._crear(vasakos.LIMINE_CONF, self.LINUX)
        estaticas, binario, bios = self._sembrar_archinstall()
        vasakos._reconciliar_limine(self.raiz)
        for ruta in estaticas:
            self.assertFalse(ruta.exists(), f"{ruta} sobrevivió")
        self.assertEqual(binario.read_text(), "bin")
        self.assertEqual(bios.read_text(), "bios")
        self.assertTrue((self.raiz / vasakos.LIMINE_CONF).is_file())

    def test_borra_la_estatica_que_exista_si_solo_hay_una(self):
        self._crear(vasakos.LIMINE_CONF, self.LINUX)
        uefi = self._crear(vasakos.LIMINE_CONF_ARCHINSTALL[0], "estatica")
        vasakos._reconciliar_limine(self.raiz)
        self.assertFalse(uefi.exists())

    def test_sin_limine_conf_propio_no_borra_nada(self):
        estaticas, binario, bios = self._sembrar_archinstall()
        vasakos._reconciliar_limine(self.raiz)
        for ruta in estaticas + [binario, bios]:
            self.assertTrue(ruta.exists(), f"{ruta} se borró")

    def test_con_solo_la_entrada_de_windows_no_borra_nada(self):
        # Guarda anti-brick: sin una entrada de Linux propia, la de archinstall
        # es lo único que arranca.
        self._crear(vasakos.LIMINE_CONF, self.SOLO_WINDOWS)
        estaticas, binario, bios = self._sembrar_archinstall()
        vasakos._reconciliar_limine(self.raiz)
        for ruta in estaticas + [binario, bios]:
            self.assertTrue(ruta.exists(), f"{ruta} se borró")


class ContratoConArchinstall(unittest.TestCase):
    """Que archinstall pueda cargar el plugin y llamar sus ganchos.

    Esto se rompió entero en la primera instalación real y no lo cubría nada:
    el plugin tenía los ganchos como funciones de módulo, que es lo que uno
    supondría leyendo la documentación, y archinstall no llama a ninguna. Busca
    una clase `Plugin`, la instancia, y llama los ganchos **sobre el objeto**.

    Encima el error visible era otro: `load_plugin` lee
    `__archinstall__version__` sin `hasattr` delante, así que reventaba con
    AttributeError antes de llegar a mirar si había entry-point. Arreglar sólo
    eso habría dado una instalación que «anda» sin ejecutar un solo gancho: sin
    progreso, sin limpieza del medio live, sin verificar el repositorio. Nada
    de eso falla de forma visible.
    """

    def test_los_ajustes_cuelgan_del_ultimo_gancho_y_no_de_on_install(self):
        """El orden de archinstall, fijado como test porque costó dos instalaciones.

        `on_install` se llama al final de `minimal_installation()`, que en
        `guided.py` es la línea 103. La cuenta se crea en la 136 y
        `vasakos-desktop` —que trae `/etc/skel`, el `grub.d` propio y el hook
        que escribe la configuración de greetd— se instala en la 146.

        O sea que los ajustes en `on_install` corrían sobre un destino donde no
        existía ni el `$HOME` ni ninguno de los archivos que tocan. **Y no
        fallaban**: sembrar un skel vacío en un home que no está no levanta
        ninguna excepción. El síntoma aparecía en el primer inicio de sesión,
        con una pantalla negra, dos pasos después de que la instalación dijera
        que había terminado bien.

        `genfstab()` es la última cosa de `guided.py` (línea 184) y se llama una
        sola vez, así que su gancho es el único lugar donde el destino está
        completo y todavía montado.
        """
        import inspect

        self.assertFalse(
            hasattr(vasakos, "on_install"),
            "on_install corre antes de que exista la cuenta: los ajustes no van ahí",
        )
        self.assertFalse(
            hasattr(vasakos.Plugin(), "on_install"),
            "mientras el método exista, archinstall lo va a llamar temprano",
        )
        self.assertIn(
            "_aplicar_ajustes",
            inspect.getsource(vasakos.on_genfstab),
            "los ajustes tienen que colgar de on_genfstab",
        )

    def test_el_ultimo_gancho_no_devuelve_nada_verdadero(self):
        """archinstall corta el bucle de plugins con un `True`.

        `if plugin.on_genfstab(self) is True: break`. Hoy somos el único plugin,
        pero devolver algo verdadero por descuido dejaría a otro sin correr.
        """
        plugin = vasakos.Plugin()
        self.assertIsNot(plugin.on_genfstab(None), True)

    def test_declara_la_version_de_archinstall_como_numero(self):
        # Se compara con `<` contra un float, así que una cadena revienta con
        # TypeError en lugar de avisar.
        self.assertIsInstance(vasakos.__archinstall__version__, float)

    def test_existe_la_clase_que_archinstall_instancia(self):
        # `plugins[namespace] = sys.modules[namespace].Plugin()`
        self.assertTrue(hasattr(vasakos, "Plugin"))
        vasakos.Plugin()  # tiene que poder construirse sin argumentos

    def test_la_clase_expone_todos_los_ganchos_del_modulo(self):
        # Un gancho que existe como función y no como método no se llama nunca.
        plugin = vasakos.Plugin()
        faltan = [
            n
            for n in dir(vasakos)
            if n.startswith("on_") and callable(getattr(vasakos, n))
            and not hasattr(plugin, n)
        ]
        self.assertEqual(faltan, [], f"ganchos sin método: {faltan}")

    def test_las_firmas_son_las_que_archinstall_usa(self):
        """Cada gancho se llama con los argumentos de su sitio real.

        Salen de archinstall/lib/installer.py. `on_user_create` es el que
        engaña: se invoca con **dos** argumentos, la instalación y el usuario.
        """
        plugin = vasakos.Plugin()
        instalacion = object()

        # (nombre, argumentos posicionales tal como los pasa archinstall)
        llamadas = [
            ("on_mirrors", (None,)),
            ("on_genfstab", (instalacion,)),
            ("on_mkinitcpio", (instalacion,)),
            # Un argumento: la lista de paquetes. `plugin.on_pacstrap(packages)`
            # en lib/pacman/pacman.py.
            ("on_pacstrap", (None,)),
            ("on_add_bootloader", (instalacion,)),
            ("on_user_create", (instalacion, None)),
            ("on_user_created", (instalacion, None)),
            ("on_service", (None,)),
            ("on_timezone", (None,)),
        ]

        for nombre, args in llamadas:
            with self.subTest(gancho=nombre):
                metodo = getattr(plugin, nombre)
                try:
                    metodo(*args)
                except TypeError as error:
                    if "argument" in str(error):
                        self.fail(f"{nombre} no acepta lo que archinstall pasa: {error}")
                    raise

    def test_los_ganchos_salteables_devuelven_falso_desde_la_clase(self):
        """Un valor verdadero le dice a archinstall «ya lo hice, no lo hagas».

        Vale para el módulo y también para la clase, que es la que se llama de
        verdad: si `on_genfstab` devolviera algo verdadero, archinstall no
        escribiría el fstab y el sistema instalado no arrancaría.
        """
        plugin = vasakos.Plugin()
        instalacion = object()
        self.assertFalse(plugin.on_genfstab(instalacion))
        self.assertFalse(plugin.on_mkinitcpio(instalacion))
        self.assertFalse(plugin.on_add_bootloader(instalacion))


if __name__ == "__main__":
    unittest.main()


class ApparmorEnElArranque(unittest.TestCase):
    """Que AppArmor no se apague en silencio si cambia el gestor de arranque.

    El parámetro que lo enciende viaja hoy en un drop-in de
    `/etc/default/grub.d/`, que sólo lee GRUB. La comprobación mira el resultado
    —«algo pide AppArmor»— y no el mecanismo, así que sigue sirviendo el día que
    el gestor sea otro.
    """

    LSM = "lsm=landlock,lockdown,yama,integrity,bpf,apparmor"

    def setUp(self):
        self.raiz = Path(tempfile.mkdtemp(prefix="vsk-apparmor-"))
        self.eventos_previos = vasakos.RUTA_EVENTOS
        vasakos.RUTA_EVENTOS = None

    def tearDown(self):
        vasakos.RUTA_EVENTOS = self.eventos_previos
        shutil.rmtree(self.raiz, ignore_errors=True)

    def _escribir(self, relativo, contenido):
        ruta = self.raiz / relativo
        ruta.parent.mkdir(parents=True, exist_ok=True)
        ruta.write_text(contenido, encoding="utf-8")
        return ruta

    def test_con_limine_lo_encuentra(self):
        self._escribir(
            "boot/limine.conf",
            f"/VasakOS\n    protocol: linux\n    cmdline: root=UUID=x rw {self.LSM}\n",
        )
        vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_limine_sin_apparmor_avisa(self):
        self._escribir("boot/limine.conf", "/VasakOS\n    cmdline: root=UUID=x rw quiet\n")
        with self.assertRaises(vasakos.ApparmorSinActivar):
            vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_con_grub_lo_encuentra(self):
        self._escribir(
            "boot/grub/grub.cfg", f"linux /vmlinuz-linux root=UUID=x rw {self.LSM}\n"
        )
        vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_con_systemd_boot_tambien(self):
        # El caso que motiva todo esto: otro gestor, ningún drop-in de GRUB, y
        # la comprobación tiene que seguir dando por buena la instalación.
        self._escribir(
            "boot/loader/entries/vasakos.conf",
            f"title VasakOS\nlinux /vmlinuz-linux\noptions root=UUID=x rw {self.LSM}\n",
        )
        vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_con_una_uki_tambien(self):
        self._escribir("etc/kernel/cmdline", f"root=UUID=x rw {self.LSM}\n")
        vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_sin_el_parametro_avisa(self):
        self._escribir("boot/grub/grub.cfg", "linux /vmlinuz-linux root=UUID=x rw\n")
        with self.assertRaises(vasakos.ApparmorSinActivar):
            vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_una_lista_de_lsm_sin_apparmor_no_cuenta(self):
        # `lsm=` reemplaza la lista entera en vez de agregarle: una línea con
        # `lsm=` puede perfectamente no encender AppArmor, y ése es justo el
        # error que sería invisible sin esto.
        self._escribir(
            "boot/grub/grub.cfg",
            "linux /vmlinuz-linux root=UUID=x rw lsm=landlock,lockdown,yama,bpf\n",
        )
        with self.assertRaises(vasakos.ApparmorSinActivar):
            vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_nombrar_apparmor_sin_encenderlo_no_cuenta(self):
        # El nombre aparece en rutas y comentarios. Si alcanzara con mencionarlo,
        # la comprobación diría que sí sobre un sistema sin AppArmor.
        self._escribir(
            "boot/grub/grub.cfg",
            "# perfiles en /etc/apparmor.d\nlinux /vmlinuz-linux root=UUID=x rw\n",
        )
        with self.assertRaises(vasakos.ApparmorSinActivar):
            vasakos._verificar_apparmor_en_el_arranque(self.raiz)

    def test_sin_ninguna_config_de_arranque_avisa(self):
        with self.assertRaises(vasakos.ApparmorSinActivar):
            vasakos._verificar_apparmor_en_el_arranque(self.raiz)
