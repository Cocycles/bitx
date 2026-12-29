// Regenerates isbinaryfile-4.0.6.json: inputs, and what legacy Bit decides for each - isbinaryfile 4.0.6's
// isBinaryFileSync(buffer), and @teambit/toolbox.string.eol's lf() (copied below as legacy has it).
//   node gen-isbinaryfile-fixture.cjs <path to node_modules/isbinaryfile (4.0.6)> > isbinaryfile-4.0.6.json
const { isBinaryFileSync } = require(process.argv[2]);
const version = require(`${process.argv[2]}/package.json`).version;
if (version !== '4.0.6') throw new Error(`isbinaryfile ${version}: legacy Bit pins 4.0.6`);

// toolbox.string.eol's lf()
const newline = /\r\n|\r|\n/g;
function lf(text) {
  if (isBinaryFileSync(text)) return text;
  const str = text.toString();
  const strReplaced = str.replace(newline, '\n');
  if (str !== strReplaced) return Buffer.from(strReplaced);
  return text;
}

const cases = [];
const add = (name, bytes) => cases.push([name, Buffer.from(bytes)]);
const a = (n, c = 'a') => [...Buffer.from(c.repeat(n))];
const txt = (s) => [...Buffer.from(s)];

add('empty', []);
const boms = { utf8: [0xef, 0xbb, 0xbf], utf32be: [0, 0, 0xfe, 0xff], utf32le: [0xff, 0xfe, 0, 0], gb18030: [0x84, 0x31, 0x95, 0x33], utf16be: [0xfe, 0xff], utf16le: [0xff, 0xfe] };
for (const [k, b] of Object.entries(boms)) {
  add(`bom ${k} alone`, b);
  add(`bom ${k} + NULs and CRLF`, [...b, 0, 0, 13, 10, 0, 1, 2, 13]);
  add(`bom ${k} truncated`, b.slice(0, b.length - 1).concat(13, 10));
}
add('bom utf32le before %PDF-', [...boms.utf32le, ...txt('%PDF-1.4\r\n')]);
add('%PDF- alone', txt('%PDF-'));
add('%PDF without dash', txt('%PDF\r\n1.4\r\n'));
add('%pdf- lowercase', txt('%pdf-1.4\r\nabc\r\n'));
add('%PDF- text-like head with CRLF', [...txt('%PDF-1.6\r%'), 0xe2, 0xe3, 0xcf, 0xd3, ...txt('\r\n1 0 obj\r\n'.repeat(60)), 0, 13, 10]);
add('leading space then %PDF-', txt(' %PDF-1.4\r\nabc\r\n'));
for (const pos of [0, 1, 255, 510, 511, 512, 513]) {
  const b = a(600); b[pos] = 0; b[700 - 100] = 13; add(`NUL at ${pos} of 600, CR after`, b.concat(13, 10));
}
for (const lead of [0xc3, 0xe2]) {
  add(`NUL right after lead ${lead.toString(16)}`, [lead, 0, ...a(98), 13, 10]);
  add(`lead ${lead.toString(16)} last byte`, [...a(60), 13, 10, lead]);
  add(`lead ${lead.toString(16)} second-to-last`, [...a(60), 13, 10, lead, 0x80]);
  add(`lead ${lead.toString(16)} at 510 of 512+`, [...a(508), 13, 10, lead, 0x80, 0x80, ...a(20)]);
  add(`lead ${lead.toString(16)} at 511 of 512+`, [...a(509), 13, 10, lead, 0x80, 0x80, ...a(20)]);
}
for (const [n, s] of [[100, 10], [100, 11], [512, 51], [512, 52], [40, 4], [40, 5], [33, 4], [32, 4]]) {
  add(`${s} of ${n} suspicious (a9) + CRLF`, [...a(n - s - 2), ...Array(s).fill(0xa9), 13, 10]);
}
add('51 suspicious in 512, more after', [...Array(51).fill(1), ...a(461), ...Array(200).fill(1), 13, 10]);
add('52 suspicious in 512', [...Array(52).fill(1), ...a(458), 13, 10]);
for (const n of [1, 6, 12, 13, 14, 20, 40]) add(`${n} emoji in text with CRLF`, txt('x'.repeat(400) + '😀'.repeat(n) + '\r\nend\r\n'));
add('emoji only', txt('😀'.repeat(30) + '\r\n'));
add('C0 7..14 and DEL', [...Array.from({ length: 40 }, (_, i) => [7, 8, 9, 10, 11, 12, 13, 14, 127][i % 9])]);
for (const c of [1, 6, 15, 27, 31]) {
  add(`5 x ${c} in 100 + CRLF`, [...a(93), ...Array(5).fill(c), 13, 10]);
  add(`12 x ${c} in 100 + CRLF`, [...a(86), ...Array(12).fill(c), 13, 10]);
}
add('ANSI colors (ESC) log with CRLF', txt('\x1b[31merror\x1b[0m: something\r\n'.repeat(10)));
const invalid = { overlong: [0xc0, 0xaf], surrogate: [0xed, 0xa0, 0x80], truncated3: [0xe2, 0x82], lonecont: [0x80], f4_90: [0xf4, 0x90, 0x80, 0x80], f5: [0xf5], ff: [0xff], latin1: [0xe9], cesu: [0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80] };
for (const [k, b] of Object.entries(invalid)) {
  add(`invalid ${k} in long text with CRLF`, [...a(200), ...b, ...txt('\r\nnext line\r\n'), ...a(100)]);
  add(`invalid ${k} in long text without CR`, [...a(200), ...b, ...txt('\nnext line\n')]);
  add(`invalid ${k} short with CRLF`, [...txt('caf'), ...b, 13, 10]);
}
add('latin-1 csv with CRLF', [...txt('name;city\r\n'), ...[].concat(...Array(20).fill([...txt('Jos'), 0xe9, ...txt(';M'), 0xfc, ...txt('nchen\r\n')]))]);
for (const s of ['a\r\r\nb', 'a\n\rb', 'a\rb\r', '\r', '\r\n', '\n', 'a\r\n\r\n\rb', 'no line breaks']) add(`eol ${JSON.stringify(s)}`, txt(s));
add('russian with CRLF', txt('Привет, мир!\r\nВторая строка.\r\n'.repeat(15)));
add('cjk with CRLF', txt('日本語のテキスト\r\n'.repeat(30)));

// pseudo-random, reproducible
let seed = 4060;
const rnd = () => (seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648;
const pools = [
  () => Math.floor(rnd() * 256),
  () => [10, 13, 97, 98, 32, 0xc3, 0xa9, 0xe2, 0x82, 0xac, 0xf0, 0x9f, 0x98, 0x80][Math.floor(rnd() * 14)],
  () => (rnd() < 0.9 ? 97 + Math.floor(rnd() * 26) : [13, 10, 0, 1, 0x80, 0xc2, 0xe0, 0xed, 0xa0, 0xff, 0xfe, 0xef, 0xbb, 0xbf][Math.floor(rnd() * 14)]),
];
const prefixes = [[], ...Object.values(boms), txt('%PDF-'), txt('%PDF')];
for (let n = 0; n < 240; n++) {
  const pool = pools[n % 3];
  const len = n < 210 ? Math.floor(rnd() * 64) : 500 + Math.floor(rnd() * 30);
  const b = rnd() < 0.3 ? [...prefixes[Math.floor(rnd() * prefixes.length)]] : [];
  for (let i = 0; i < len; i++) b.push(pool());
  add(`random ${n}`, b);
}

const out = cases.map(([name, b]) => {
  const l = lf(b);
  return { name, in: b.toString('hex'), binary: isBinaryFileSync(b), out: Buffer.compare(l, b) === 0 ? null : l.toString('hex') };
});
process.stdout.write(`${JSON.stringify(out, null, 0).replace(/\},\{/g, '},\n{')}\n`);
