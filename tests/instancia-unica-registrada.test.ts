/**
 * Guardia del registro de instancia única en el backend.
 *
 * Reabrir el instalador trae al frente la ventana que ya está gracias a
 * `tauri-plugin-single-instance`, registrado en `lib.rs`. Si alguien saca ese
 * registro, la app vuelve a levantar un segundo backend (y otro canal
 * privilegiado con el ayudante root) sin que nada falle al compilar. Y tiene
 * que ir **después** del diario (`tauri_plugin_vsk_journal`): el gancho de
 * pánico del diario se instala primero. Ver Vasak-OS/.github#60.
 */

import { describe, expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const RAIZ = join(fileURLToPath(new URL('.', import.meta.url)), '..');
const LIB_RS = join(RAIZ, 'src-tauri', 'src', 'lib.rs');

describe('registro de instancia única en lib.rs', () => {
	const fuente = readFileSync(LIB_RS, 'utf8');

	test('hay un lib.rs con contenido para mirar', () => {
		expect(fuente.trim().length).toBeGreaterThan(0);
	});

	test('el instalador registra el plugin de instancia única', () => {
		expect(fuente).toContain('tauri_plugin_single_instance::init(');
	});

	test('la segunda invocación trae al frente la ventana existente', () => {
		expect(fuente).toContain('instancia_unica::traer_al_frente(app)');
	});

	test('el registro de instancia única va después del diario', () => {
		const diario = fuente.indexOf('tauri_plugin_vsk_journal::init');
		const unica = fuente.indexOf('tauri_plugin_single_instance::init(');
		expect(diario).toBeGreaterThanOrEqual(0);
		expect(unica).toBeGreaterThan(diario);
	});
});
