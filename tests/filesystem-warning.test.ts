/**
 * El aviso de «sin rollback» de la pantalla de disco.
 *
 * El rollback (snapper + grub-btrfs) sólo existe sobre btrfs. Quien elige ext4
 * o XFS tiene que enterarse ahí, antes de instalar, y no el día que lo necesita.
 * El aviso no bloquea nada: se comprueba que aparece sólo con ext4/XFS.
 */

import { afterEach, beforeEach, describe, expect, test } from 'bun:test';
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { useInstalacionStore } from '@/stores/instalacion';
import DiskView from '@/views/DiskView.vue';
import { olvidarTodo, responder } from './dobles';

const GIB = 1024 ** 3;

let view: VueWrapper | null = null;

beforeEach(() => {
	olvidarTodo();
	setActivePinia(createPinia());
	responder('sondear_sistema', {
		firmware: 'uefi',
		memoria_bytes: 16 * GIB,
		cpu: 'CPU de prueba',
		nucleos: 8,
		hay_red: true,
		virtualizacion: null,
	});
	responder('pasos_de_instalacion', ['particionar']);
	responder('catalogos', { zonas: ['UTC'], idiomas: ['es_AR'], teclados: ['us'] });
	responder('sondear_discos', []);
	responder('sondear_discos_con_sistemas', []);
	responder('preparar_ayudante', null);
	responder('ayudante_listo', false);
	responder('puntos_de_montaje', ['/', '/boot', '/home']);
});

afterEach(() => {
	view?.unmount();
	view = null;
});

async function montar() {
	const store = useInstalacionStore();
	view = mount(DiskView);
	await flushPromises();
	return store;
}

describe('aviso de sin rollback al elegir el sistema de archivos', () => {
	test('con btrfs, que es el de siempre, no aparece el aviso', async () => {
		const store = await montar();

		expect(store.eleccion.sistemaArchivos).toBe('btrfs');
		expect(view?.text()).not.toContain('disco.sinRollback');
	});

	for (const fs of ['ext4', 'xfs'] as const) {
		test(`elegir ${fs} muestra el aviso, y volver a btrfs lo saca`, async () => {
			const store = await montar();

			store.eleccion.sistemaArchivos = fs;
			await flushPromises();
			expect(view?.text()).toContain('disco.sinRollbackTitulo');
			expect(view?.text()).toContain('disco.sinRollback');

			store.eleccion.sistemaArchivos = 'btrfs';
			await flushPromises();
			expect(view?.text()).not.toContain('disco.sinRollback');
		});
	}
});
