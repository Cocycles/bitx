// Bundles the app into dist/ (index.html + hashed assets/), which bit-core's build.rs embeds into bitx.
// `--watch`: rebuilds on change (run bitx with BITX_UI_DIST=dist to serve it without rebuilding bitx - planned).
import { build, context } from 'esbuild';
import { mkdirSync, rmSync, writeFileSync, readFileSync } from 'node:fs';
import { basename } from 'node:path';

const watch = process.argv.includes('--watch');
const options = {
  entryPoints: ['src/main.tsx'],
  bundle: true,
  minify: !watch,
  sourcemap: watch ? 'inline' : false,
  format: 'esm',
  target: 'es2022',
  outdir: 'dist/assets',
  entryNames: '[name]-[hash]',
  metafile: true,
  define: { 'process.env.NODE_ENV': JSON.stringify(watch ? 'development' : 'production') },
  loader: { '.svg': 'dataurl' },
  plugins: [
    {
      name: 'index-html',
      setup(b) {
        b.onEnd((res) => {
          if (res.errors.length) return;
          const outs = Object.keys(res.metafile.outputs);
          const js = outs.find((o) => o.endsWith('.js'));
          const css = outs.find((o) => o.endsWith('.css'));
          const html = readFileSync('src/index.html', 'utf8')
            .replace('<!--css-->', css ? `<link rel="stylesheet" href="/assets/${basename(css)}">` : '')
            .replace('<!--js-->', `<script type="module" src="/assets/${basename(js)}"></script>`);
          writeFileSync('dist/index.html', html);
        });
      },
    },
  ],
};

rmSync('dist', { recursive: true, force: true });
mkdirSync('dist/assets', { recursive: true });
if (watch) {
  const ctx = await context(options);
  await ctx.watch();
  console.log('watching src/ → dist/');
} else {
  const res = await build(options);
  const size = Object.values(res.metafile.outputs).reduce((n, o) => n + o.bytes, 0);
  console.log(`dist/ ${(size / 1024).toFixed(0)} KB`);
}
