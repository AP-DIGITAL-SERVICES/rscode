import { expect, test } from 'bun:test';
import { join } from 'node:path';
import { installerIdentity } from './installer-identity.ts';

const product = {
	publisherUrl: 'https://factory.cfly.ai',
	supportUrl: 'https://factory.cfly.ai/docs',
	updateUrl: 'https://ide-downloads.cfly.ai/ide/rscode',
	win32AppId: {
		user: { x64: '{{D872F23A-4947-440E-9D56-BFD79B41AAE4}', arm64: '{{5309A03A-BEF5-40B2-AF53-DAF529572D0D}' },
		system: { x64: '{{401A5C95-80B9-4BBD-88CD-FF9BBB8404E8}', arm64: '{{7A9E4A45-CAFE-40C1-A661-C6CE6E469EEF}' },
	},
};

test('the installer identity is the product\'s URLs and AppId GUIDs, as iscc defines', () => {
	expect(installerIdentity(product)).toEqual({
		PublisherUrl: 'https://factory.cfly.ai',
		SupportUrl: 'https://factory.cfly.ai/docs',
		UpdatesUrl: 'https://ide-downloads.cfly.ai/ide/rscode',
		AppIdUserX64: '{{D872F23A-4947-440E-9D56-BFD79B41AAE4}',
		AppIdUserArm64: '{{5309A03A-BEF5-40B2-AF53-DAF529572D0D}',
		AppIdSystemX64: '{{401A5C95-80B9-4BBD-88CD-FF9BBB8404E8}',
		AppIdSystemArm64: '{{7A9E4A45-CAFE-40C1-A661-C6CE6E469EEF}',
	});
});

test('port/product.json carries a complete installer identity, distinct per target', async () => {
	const real = JSON.parse(await Bun.file(join(import.meta.dir, '../../product.json')).text());
	const identity = installerIdentity(real);
	expect(new Set(Object.values(identity).filter(value => value.startsWith('{{'))).size).toBe(4);
});

test('a missing or non-https URL is rejected', () => {
	for (const key of ['publisherUrl', 'supportUrl', 'updateUrl'] as const) {
		const bad = { ...product, [key]: key === 'updateUrl' ? 'http://insecure.example' : undefined };
		expect(() => installerIdentity(bad)).toThrow('https product URL');
	}
});

test('a missing or malformed GUID is rejected', () => {
	const missing = { ...product, win32AppId: { ...product.win32AppId, user: { x64: product.win32AppId.user.x64 } } };
	expect(() => installerIdentity(missing)).toThrow('win32AppId GUID');
	const malformed = { ...product, win32AppId: { ...product.win32AppId, user: { ...product.win32AppId.user, arm64: 'not-a-guid' } } };
	expect(() => installerIdentity(malformed)).toThrow('win32AppId GUID');
});
