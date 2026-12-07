import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { defineConfig, version as vite } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// The UI's own build, for About NeoPDU: Svelte's and Vite's versions, and the commit it was built from
// (modified: web/ had changes not yet committed). Git takes no optional locks, so it never rewrites the index.
const here = fileURLToPath(new URL('.', import.meta.url));
const git = (...args: string[]): string | null => {
  try {
    return execFileSync('git', args, { cwd: here, env: { ...process.env, GIT_OPTIONAL_LOCKS: '0' } }).toString().trim();
  } catch {
    return null;
  }
};
const commit = git('rev-parse', '--short=10', 'HEAD');
const status = commit === null ? null : git('status', '--porcelain', '--', '.');
const version = (path: string) => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8')).version as string;
const ui = {
  version: version('./package.json'),
  svelte: version('./node_modules/svelte/package.json'),
  vite,
  commit,
  modified: status === null ? null : status !== '',
};

// Development: run `pxd --sim --no-tls` (127.0.0.1:8080) and `npm run dev`; API calls are proxied.
export default defineConfig({
  plugins: [svelte()],
  define: { __UI_BUILD__: JSON.stringify(ui) },
  server: {
    proxy: { '/api': { target: 'http://127.0.0.1:8080', changeOrigin: false } },
  },
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    target: 'es2020',
    cssCodeSplit: false,
    reportCompressedSize: true,
  },
});
