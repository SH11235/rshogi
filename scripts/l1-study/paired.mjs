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
function run(bin, commands, model='ramu') {
  const r = spawnSync(process.execPath, [runner, bin], {
    input: [...configs.map(s=>s.replace('ramu.bin',model+'.bin')),...commands,'quit',''].join('\n'), encoding:'utf8',
    maxBuffer: 64 * 1024 * 1024, timeout: 15*60*1000
  });
  if (r.error || r.status !== 0 || !r.stdout.includes('readyok') ||
      /Error parsing position|Error loading NNUE|Error: No NNUE/i.test(r.stdout)) {
    console.error(r.stdout, r.stderr, r.error, r.signal, bin);
    throw Error('engine initialization or benchmark failed: '+r.status);
  }
  if (false) console.log(r.stderr.split('\n').filter(x=>x.includes('SPARSE_DENSITY')).at(-1));
  return r.stdout.trim().split(/\r?\n/);
}
const bins=process.argv.slice(2);
const positions=[];
const openings=['7g7f 3c3d 2g2f 8c8d 2f2e 8d8e 6i7h 4a3b','2g2f 8c8d 7g7f 3c3d 8h2b+ 3a2b','7g7f 3c3d 7f7e 8c8d','5g5f 3c3d 2h5h 8c8d'];
for (const g of openings){
  const lines=run('sparse-data/base.wasm',['position startpos moves '+g,'sparsegen']);
  const ss=lines.filter(x=>x.startsWith('SPARSE_POS ')).map(x=>x.slice(11));
  assert.equal(ss.length,81);
  for(const i of [7,18,33,46,63,78])if (!positions.includes(ss[i]))positions.push(ss[i]);
}
assert(positions.length>=20);
console.log('ROOTS',JSON.stringify(positions));
const depth=Number(process.env.DEPTH || 11), warmDepth=9;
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

let expected;
const trials=Number(process.env.TRIALS||8);
const ratios = bins.map(()=>[]);
for (let t=0;t<trials;t++){
  let order=bins.map((_,k)=>(k+Math.floor(t/2))%bins.length);
  if(t%2) order.reverse();
  let stats=[];
  for (const k of order){
    const [label,model]=bins[k].split(':');
    const rows=parse(run('sparse-data/'+label+'.wasm',commands,model));
    if(expected)assert.deepEqual(checksum(rows),expected);
    else { expected=checksum(rows); console.log('CHECKSUM',JSON.stringify(expected)); }
    assert(rows.every(r=>r.depth===depth));
    let [nodes,ms]=total(rows);assert(ms>0);
    stats[k]={id:bins[k],nodes,ms,nps:nodes*1000/ms,times:rows.map(r=>r.time)};
  }
  console.log('TRIAL',JSON.stringify({t,order,stats}));
  stats.forEach((v,i)=>ratios[i].push(100*(v.nps/stats[0].nps-1)));
}
console.log('RESULT',JSON.stringify(bins.map((id,i)=>({id,median:median(ratios[i]),wins:ratios[i].filter(v=>v>0).length,ratios:ratios[i]}))));
