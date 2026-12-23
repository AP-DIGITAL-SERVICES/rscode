import { expect, test } from 'bun:test';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { release } from './release.ts';

for (const suffix of ['', '-insider']) {
	test(`Windows release manifest hashes final packages for ${suffix || 'stable'}`, async () => {
		const root = mkdtempSync(join(tmpdir(), 'win-release-'));
		try {
			const version = `1.151.0.2${suffix}`;
			const ref = `refs/tags/v${version}`;
			const product = { version: `1.151.0${suffix}`, release: 2, quality: suffix ? 'insider' : 'stable', commit: 'abc', date: new Date().toISOString(), updateUrl: 'https://example.org' };
			const arch = 'x64';
			await Bun.write(join(root, 'native/target', `RSCode-win32-${arch}/resources/app/product.json`), JSON.stringify(product));
			const out = join(root, 'release', arch);
			const zip = `RSCode-${version}-win32-${arch}.zip`;
			const setup = `RSCodeUserSetup-${arch}-${version}.exe`;
			await Bun.write(join(out, zip), `signed ${zip}`);
			await Bun.write(join(out, setup), `signed ${setup}`);
			await expect(release('feeds', root, 'other', ref)).rejects.toThrow('Unexpected');
			await expect(release('feeds', root, 'abc', ref + '-wrong')).rejects.toThrow('Unexpected');
			await release('feeds', root, 'abc', ref);
			const channel = suffix ? 'dev' : 'stable';
			const manifest = await Bun.file(join(out, channel, 'update-manifest.json')).json();
			expect(manifest.channel).toBe(channel);
			expect(manifest.version).toBe(version);
			expect(manifest.platforms[`win32-${arch}`]).toEqual({ name: zip, url: `${product.updateUrl}/${channel}/${version}/win32-${arch}/${zip}`, sha256: createHash('sha256').update(`signed ${zip}`).digest('hex') });
			expect(manifest.platforms[`win32-${arch}-user`]).toEqual({ name: setup, url: `${product.updateUrl}/${channel}/${version}/win32-${arch}-user/${setup}`, sha256: createHash('sha256').update(`signed ${setup}`).digest('hex') });
		} finally {
			rmSync(root, { recursive: true, force: true });
		}
	});
}
