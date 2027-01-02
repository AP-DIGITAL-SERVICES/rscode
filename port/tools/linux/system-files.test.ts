import { expect, test } from 'bun:test';
import { fill, openFolders } from './system-files.ts';
import { stable } from './fixture.ts';

test('openFolders adds inode/directory to the first MimeType line', () => {
	const entry = '[Desktop Entry]\nName=RSCode\nMimeType=application/x-rscode-workspace;\n\n[Desktop Action new-empty-window]\nName=New Empty Window\n';
	expect(openFolders(entry)).toBe(entry.replace('MimeType=', 'MimeType=inode/directory;'));
});

test('fill substitutes the product\'s homepage', () => {
	expect(fill(stable, 'URL: @@HOMEPAGE@@')).toBe('URL: https://github.com/rokartur/rscode');
	expect(fill({ ...stable, homepageUrl: 'https://factory.cfly.ai' }, 'URL: @@HOMEPAGE@@')).toBe('URL: https://factory.cfly.ai');
});
