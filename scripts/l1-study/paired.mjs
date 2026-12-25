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
    console.error(r.stdout, r.stderr, r.error);
    throw Error('engine initialization or benchmark failed: '+r.status);
  }
  if (false) console.log(r.stderr.split('\n').filter(x=>x.includes('SPARSE_DENSITY')).at(-1));
  return r.stdout.trim().split(/\r?\n/);
}
const bins=process.argv.slice(2);
const positions = ["lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1","lnsgkgsnl/1r7/1pppp1bpp/p4pp2/7P1/2P5P/PP1PPPP2/1B5R1/LNSGKGSNL b - 9","lns1kg1nl/1r2gs3/2ppp1bpp/p4pp2/1p5P1/P1P2P2P/1P1PPSP2/1B5R1/LNSGKG1NL b - 17","l3k2nl/1r1sgsg2/2npp1bpp/p1p2pp2/1p5PP/P1PP1P3/1PB1PSP2/2S4R1/LN1GKG1NL b - 25","l4k1nl/1r1sgbg2/2np1s1pp/p1p1ppp2/1p5PP/P1PPPP3/1PBS1SP2/2G1G2R1/LN2K2NL b - 33","l4k2l/1r1sg1g2/2npbsn1p/p1p1p1pp1/5P2P/P1PPP1P2/1P1S1SB2/2G1GK1R1/LN5NL b P2p 49","l4k2l/3s2g2/2n1bgnpp/pr1ppsp2/2P5P/P2PPBP2/1PNS1S1R1/2G1GK3/L6NL b 3P2p 65","l4k3/3s2g1l/2n1bg1p1/pr1p2p1p/2P1Pn3/P1SP1BP2/1PN4R1/2G1GK3/L6NL b S3Ps4p 81","lnsgkgsnl/1r5b1/p1ppppppp/9/1p5P1/9/PPPPPPP1P/1B5R1/LNSGKGSNL b - 5","lnsgk1snl/1r4gb1/p1pppppPp/7R1/9/1P7/PpPPPPP1P/1B7/LNSGKGSNL b P 13","lnsgk2nl/1r4gs1/p1pppp2p/6p2/6b2/1P2R4/P1PPPPP1P/1S7/LN1GKGSNL b B2Pp 21","ln1gk2nl/1r4gs1/p2ppp2p/2ps2p2/6b2/1P2RP3/P1PPP1P1P/1SGK2G2/LN4SNL b B2Pp 29","ln1gk2nl/1r3bgs1/p2p1p2p/2ps2p2/4pP1P1/1P1R2P2/P1PPP3P/1SGK2G2/LN4SNL b BPp 37","lr2k2nl/4g1gs1/p1np1p2p/2p3p2/3s1P1P1/1P3GP+B1/P1PPP3P/1SGK1S1r1/LN5NL b B2Pp 53","lr5nl/3gk1gs1/p1np1p2p/2pnn1p2/3s1P1P1/1P2GBP2/P1PPP1+BpP/3K1S3/L1S5L b R2Pg 69","lr4gnl/3gk2s1/p3gp2p/2ppn1pN1/2g2P1P1/1Pn3P2/P1BPP+B1pP/1p3S3/L1S1K3L b RSPp 85"];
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
