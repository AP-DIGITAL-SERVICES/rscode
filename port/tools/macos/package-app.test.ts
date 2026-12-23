import { expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const packageApp = readFileSync(join(import.meta.dir, 'package-app'), 'utf8');

// The hardened runtime denies a capture device unless the bundle both declares why it wants it (Info.plist) and is
// signed for it (build/azure-pipelines/darwin/app-entitlements.plist). Missing either one fails silently at runtime,
// with no prompt and no entry in System Settings, so the only cheap guard is the packaging script itself.
test('the packaged app asks for the microphone and the camera and is signed for both', () => {
	for (const key of ['NSMicrophoneUsageDescription', 'NSCameraUsageDescription']) {
		expect(packageApp).toContain(`\t${key}: \``);
	}
	for (const entitlement of ['com.apple.security.device.audio-input', 'com.apple.security.device.camera']) {
		expect(packageApp).toContain(`<key>${entitlement}</key><true/>`);
	}
});

// cfly.cfactory's bin/cfactory is a Bun-compiled binary: it extracts librust_pty.dylib from itself and dlopens
// it, which the hardened runtime's library validation rejects ("different Team IDs", ERR_DLOPEN_FAILED) unless
// the binary is signed with bun's entitlements. Without them every extension PTY dies with "Failed to create PTY".
test("the bundled cfactory CLI is signed with bun's entitlements", () => {
	expect(packageApp).toContain('extensions/cfactory/bin/cfactory');
});

// WI3: the integrated browser tabs run on CEF. CEF spawns its GPU/renderer/plugin processes from helper apps
// named after the main bundle's CFBundleName; a missing helper or a helper without the V8 entitlements dies at
// runtime, so the packaging script is the cheapest place to pin the layout down.
test('the packaged app embeds the CEF framework and its helper apps', () => {
	expect(packageApp).toContain('Chromium Embedded Framework.framework');
	// The helper suffix list CEF looks up, spelled the same in embedCef and the signing step.
	expect(packageApp.match(/\['', ' \(GPU\)', ' \(Renderer\)', ' \(Plugin\)', ' \(Alerts\)'\]/g)).toHaveLength(2);
	expect(packageApp.match(/Helper\$\{suffix\}/g)).toHaveLength(2);
	expect(packageApp).toContain('LSBackgroundOnly');
	expect(packageApp).toContain('rscode.helper.entitlements');
});
