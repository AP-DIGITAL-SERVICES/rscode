// The Windows installer's identity, from the packaged product.json (port/product.json): the URLs the wizard shows
// and the AppId GUIDs Windows knows the app by — two products must never share an AppId (Windows treats them as one
// app, and an install would offer to "upgrade" the other product). `user-setup` passes them to iscc as -D defines.
export function installerIdentity(product: Record<string, unknown>): Record<string, string> {
	const urls: Record<string, unknown> = { PublisherUrl: product.publisherUrl, SupportUrl: product.supportUrl, UpdatesUrl: product.updateUrl };
	for (const [key, value] of Object.entries(urls)) {
		if (typeof value !== 'string' || !value.startsWith('https://')) throw new Error(`Expected an https product URL for ${key}`);
	}
	const appIds: Record<string, unknown> = Object.fromEntries(
		['user', 'system'].flatMap(scope => ['x64', 'arm64'].map(arch => [`AppId${scope[0].toUpperCase()}${scope.slice(1)}${arch === 'x64' ? 'X64' : 'Arm64'}`, (product.win32AppId as Record<string, Record<string, string>> | undefined)?.[scope]?.[arch]])),
	);
	for (const [key, value] of Object.entries(appIds)) {
		if (typeof value !== 'string' || !/^\{\{[0-9A-Fa-f-]{36}\}$/.test(value)) throw new Error(`Expected a product win32AppId GUID for ${key}`);
	}
	return { ...(urls as Record<string, string>), ...(appIds as Record<string, string>) };
}
