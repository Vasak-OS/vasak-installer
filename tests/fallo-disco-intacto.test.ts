/**
 * El texto del panel de error cuando la instalación falla.
 *
 * Si se frenó antes de formatear (la compuerta de espejos o el chequeo de
 * conflictos), el disco quedó intacto y decir «quedó a medias» asusta sin
 * motivo. Con `discoIntacto` el panel usa el texto neutro.
 */

import { afterEach, beforeEach, describe, expect, test } from 'bun:test';
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { useInstalacionStore } from '@/stores/instalacion';
import InstallationView from '@/views/InstallationView.vue';
import { olvidarTodo } from './dobles';

const vistas = new Set<{ unmount: () => void }>();

beforeEach(() => {
	olvidarTodo();
	setActivePinia(createPinia());
});

afterEach(() => {
	for (const vista of vistas) vista.unmount();
	vistas.clear();
});

async function conFallo(discoIntacto: boolean) {
	const store = useInstalacionStore();
	store.fallo = 'el espejo no responde';
	store.discoIntacto = discoIntacto;
	const vista = mount(InstallationView);
	vistas.add(vista);
	await nextTick();
	return vista;
}

describe('el panel de fallo según el estado del disco', () => {
	test('con el disco intacto muestra el texto neutro y no el de «a medias»', async () => {
		const vista = await conFallo(true);

		expect(vista.text()).toContain('instalacion.falloTextoIntacto');
		expect(vista.text().replace('instalacion.falloTextoIntacto', '')).not.toContain(
			'instalacion.falloTexto'
		);
	});

	test('con el disco tocado muestra el texto de «a medias»', async () => {
		const vista = await conFallo(false);

		expect(vista.text()).toContain('instalacion.falloTexto');
		expect(vista.text()).not.toContain('instalacion.falloTextoIntacto');
	});
});
