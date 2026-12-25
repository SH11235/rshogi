import { spawnSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import assert from 'node:assert/strict';

const runner = 'scripts/run_wasi.mjs';
const configs = [
  'setoption name Threads value 1',
  'setoption name USI_Hash value 16',
  'setoption name EvalHash value 0',
  'setoption name USI_OwnBook value false',
  'setoption name FV_SCALE value 14',
  'setoption name EvalFile value sparse-data/ramu.bin',
  'setoption name LS_BUCKET_MODE value progresskpabsq16',
  'setoption name LS_PROGRESS_BUCKETS value 8',
  'setoption name LS_PROGRESS_COEFF value sparse-data/progress.bin',
  'isready',
];
function run(bin, commands, allowTrace = false) {
  const r = spawnSync(process.execPath, [runner, bin], {
    input: [...configs,...commands,'quit',''].join('\n'), encoding:'utf8',
    maxBuffer: 64 * 1024 * 1024, timeout: 15*60*1000
  });
  if (r.error || r.status !== 0 || !r.stdout.includes('readyok') ||
      /Error parsing position|Error loading NNUE|Error: No NNUE/i.test(r.stdout)) {
    console.error(r.stdout, r.stderr, r.error);
    throw Error('engine initialization or benchmark failed: '+r.status);
  }
  if (allowTrace) console.log(r.stderr.split('\n').filter(x=>x.includes('SPARSE_DENSITY')).at(-1));
  return r.stdout.trim().split(/\r?\n/);
}
const [base, candidate, trace] = process.argv.slice(2);
assert(base && candidate);
const positions = [];
for (const opening of ['position startpos','position startpos moves 2g2f 8c8d 2f2e 8d8e']) {
  let result=run(base,[opening,'sparsegen']);
  const pos=result.filter(x=>x.startsWith('SPARSE_POS ')).map(x=>x.slice(11));
  assert.equal(pos.length,81,'incomplete trajectory');
  for (const k of [0,8,16,24,32,48,64,80]) {
    if (!positions.includes(pos[k])) positions.push(pos[k]);
  }
}
writeFileSync('sparse-positions.json',JSON.stringify(positions,null,2));
console.log('POSITIONS', JSON.stringify(positions));
assert(positions.length >= 12);
const depth=10, warmDepth=8;
const command = (pos,d) => ['usinewgame','position sfen '+pos,'eval','go depth '+d];
const commands = [...positions.slice(0,3).flatMap(p=>command(p,warmDepth)), ...positions.flatMap(p=>command(p,depth))];
function parse(lines) {
  const rows=[];
  let evalScore, infos=[];
  for (const line of lines) {
    const m=line.match(/^info string Static eval: (-?\d+)$/);
    if(m) {evalScore=Number(m[1]);infos=[];}
    if(line.startsWith('info depth ') && /\snodes\s+\d+/.test(line)) infos.push(line);
    if(line.startsWith('bestmove ')) {
      assert.notEqual(evalScore, undefined);
      const info=infos.at(-1);
      assert(info,'missing search report: '+line);
      const field=(key)=>Number(info.match(new RegExp('(?:^| )'+key+' (\\d+)'))?.[1]);
      const row={eval:evalScore,nodes:field('nodes'),depth:field('depth'),time:field('time'),best:line,
        score:info.match(/\bscore (?:cp|mate) -?\d+/)?.[0], pv:info.match(/\bpv (.+)$/)?.[1]};
      assert(Number.isFinite(row.time) && row.nodes>0 && row.score && row.pv,JSON.stringify(row));
      rows.push(row); evalScore=undefined;infos=[];
    }
  }
  assert.equal(rows.length,positions.length+3);
  return rows.slice(3);
}
const median = a => {const s=[...a].sort((a,b)=>a-b);return (s[(s.length-1)>>1]+s[s.length>>1])/2;};
const checksum = a => a.map(({time,...r})=>r);
const total = a => a.reduce((acc,r)=>[acc[0]+r.nodes,acc[1]+r.time],[0,0]);
const ratios=[];
let expected;
for(let pair=0;pair<8;pair++){
  const order=pair%2?[candidate,base]:[base,candidate];
  const out={};
  for(const bin of order){
    const rows=parse(run(bin,commands));
    if(expected) assert.deepEqual(checksum(rows),expected,'search result mismatch');
    else expected=checksum(rows);
    const [nodes,ms]=total(rows);assert(ms>0);
    out[bin]={nodes,ms,nps:nodes*1000/ms,rows};
  }
  const ratio=out[candidate].nps/out[base].nps;ratios.push(ratio);
  console.log('PAIR',JSON.stringify({pair,ratio,baseline:out[base],candidate:out[candidate]}));
}
const med=median(ratios);
console.log('RESULT',JSON.stringify({positions:positions.length,depth,ratios,medianNpsGain:(med-1)*100,positivePairs:ratios.filter(x=>x>1).length,
  // conservative screening threshold; independent second run/platform required before product merge
  passes: med>=1.02 && ratios.filter(x=>x>1).length>=7}));
if(trace) run(trace,commands,true);
