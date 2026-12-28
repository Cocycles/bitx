// A file's type icon (the set legacy Bit uses, served by Bit); its extension as text when offline.
import { useState } from 'react';

const BASE = 'https://static.bit.dev/file-icons/';
const BY_EXT: Record<string, string> = {
  ts: 'typescript', mts: 'typescript', cts: 'typescript', tsx: 'reactts', js: 'js', mjs: 'js', cjs: 'js', jsx: 'reactjs',
  json: 'json', md: 'markdown', mdx: 'mdx', css: 'css', scss: 'scss', less: 'less', html: 'html', svg: 'svg',
  png: 'image', jpg: 'image', jpeg: 'image', gif: 'image', webp: 'image', rs: 'rust', py: 'python', go: 'go', java: 'java',
  yml: 'yaml', yaml: 'yaml', toml: 'toml', sh: 'shell', graphql: 'graphql', gql: 'graphql',
};

export function FileTypeIcon({ path, size = 15 }: { path: string; size?: number }) {
  const [failed, setFailed] = useState(false);
  const name = path.split('/').pop() ?? path;
  const ext = name.includes('.') ? name.slice(name.lastIndexOf('.') + 1).toLowerCase() : '';
  const test = /\.(spec|test)\.[jt]sx?$/.test(name);
  const icon = test ? (/\.[t]sx?$/.test(name) ? 'testts' : 'testjs') : BY_EXT[ext];
  if (failed || !icon) return <span className={`ext ext-${ext}`}>{ext.slice(0, 4) || '·'}</span>;
  return <img className="ficon" src={`${BASE}file_type_${icon}.svg`} width={size} height={size} alt="" loading="lazy" onError={() => setFailed(true)} />;
}
