// Isolated pinned upstream arithmetic control; no application imports or database.
const fs = require('node:fs');
const vm = require('node:vm');
const crypto = require('node:crypto');
const { stripTypeScriptTypes } = require('node:module');
const sourcePath = 'docs/research/dedup-500/evidence/stashapp--stash-box/remaining-pinned/frontend/src/pages/scenes/fingerprintClusters/clusterLayout.ts';
const bytes = fs.readFileSync(sourcePath);
const sha = crypto.createHash('sha256').update(bytes).digest('hex');
const review = JSON.parse(fs.readFileSync('docs/research/dedup-500/stashbox357-source-review-v21-20261103.json'));
const pin = review.reads.find(x => x.path.endsWith('/clusterLayout.ts'));
if (sha !== pin.sha256) throw new Error('Source pin drift');
const source = bytes.toString('utf8');
const start = source.indexOf('const popcount32 =');
const end = source.indexOf('export const dominantScene', start);
if (start < 0 || end < 0) throw new Error('Extraction boundaries missing');
const excerpt = source.slice(start, end);
const javascript = stripTypeScriptTypes(excerpt);
const context = vm.createContext(Object.create(null));
vm.runInContext(javascript + '\nthis.measureHamming = hammingHex;', context, {timeout: 1000});
const hamming = context.measureHamming;
const hex = n => n.toString(16).padStart(16, '0');
function oracle(a,b) {
  let xor = a ^ b, count = 0;
  while (xor) { count += Number(xor & 1n); xor >>= 1n; }
  return count;
}
let checked = 0;
function check(a,b) {
  const actual = hamming(hex(a), hex(b)), expected = oracle(a,b);
  if (actual !== expected) throw new Error(`Mismatch ${hex(a)} ${hex(b)}: ${actual} != ${expected}`);
  checked++;
}
const max = (1n << 64n) - 1n;
for (const a of [0n,1n,1n<<31n,1n<<32n,1n<<63n,max])
  for (const b of [0n,1n,1n<<31n,1n<<32n,1n<<63n,max]) check(a,b);
for (let i=0; i<64; i++) {
  const a = 1n << BigInt(i);
  check(0n,a); check(max,a); check(a,a);
  for (let j=0; j<64; j++) check(a,1n<<BigInt(j));
}
let seed=0x123456789abcdef0n;
function next() {
  seed ^= seed << 13n; seed &= max;
  seed ^= seed >> 7n;
  seed ^= seed << 17n; seed &= max;
  return seed;
}
for (let i=0;i<10000;i++) check(next(),next());
const invalidExamples = [
  {a:'zzzzzzzzzzzzzzzz',b:'0000000000000000'},
  {a:'00000000000000001',b:'0000000000000000'},
  {a:'',b:'0000000000000000'},
].map(x => ({...x, observed_distance:hamming(x.a,x.b)}));
process.stdout.write(JSON.stringify({
  repository:review.repository,commit:review.commit,
  scope:'Only extracted upstream popcount32/hammingHex; TypeScript annotations stripped by Node built-in. Not full upstream tests, browser layout, GraphQL, Go or DB qualification.',
  source:sourcePath,source_sha256:sha,
  excerpt_sha256:crypto.createHash('sha256').update(excerpt).digest('hex'),
  node_version:process.version,canonical_pairs_checked:checked,
  canonical_mismatches:0,independent_oracle:'BigInt xor and per-bit count',
  invalid_examples:invalidExamples,
},null,2)+'\n');
