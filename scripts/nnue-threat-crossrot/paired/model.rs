//! 計測専用の合成モデル。実戦には使わない。
use nnue_format::{LayerStackWeights, LayerStackHead,layerstack_weights::FtQa};
use shogi_features::{FeatureSet,ThreatProfile};
use std::io::{BufWriter,Write};
fn main() {
 let mut seed=17713u64;
 let mut noise=|span:i32| {seed^=seed<<13;seed^=seed>>7;seed^=seed<<17;
   ((seed>>16)%(2*span+1) as u64) as i32 - span };
 let width=1536usize;
 // 3種のモデルで駒の表・後段を同じ乱数にする
 let spec=FeatureSet::HalfKaHmMerged.spec().with_threat_profile(ThreatProfile::Full);
 let mut net=LayerStackWeights::zeroed_with_head(spec,width,16,64,16,LayerStackHead::DenseConcat);
 net.ft_qa=FtQa::Qa255;
 net.bucket_spec=Some("ownking:2/3/7+oppking:2/3/7".parse().unwrap());
 for v in &mut net.ft_b{*v=(28+noise(66)) as f32/255.;}
 let offset=spec.base_ft_in()*width;
 for v in &mut net.ft_w[..offset]{*v=noise(12) as f32/255.;}
 for v in &mut net.l1_b{*v=noise(100) as f32/8128.;}
 for (i,v) in net.l1_w.iter_mut().enumerate(){
    let j=i%768;
    let w=noise(9);
    *v=if j<256{w as f32/64.}else{0.};
 }
 for v in &mut net.l2_w{*v=noise(8) as f32/64.;}
 for v in &mut net.l3_w{*v=noise(20) as f32/64.;}
 for v in &mut net.ft_w[offset..]{*v=noise(11) as f32/255.;}
 let save=|net:&LayerStackWeights,name:&str| {
 let mut out=BufWriter::with_capacity(1<<20,std::fs::File::create(format!("data/{name}.bin")).unwrap());
 net.save_quantised(&mut out,Some(14)).unwrap();out.flush().unwrap();};
 save(&net,"full");
 for w in [768usize,512]{
   let n=net.feature_set.threat_dims();
   let old=net.feature_set.threat_width(width);
   for i in 0..n{
     for half in 0..2{
       let a=offset+i*old+half*old/2;let b=offset+i*w+half*w/2;
       net.ft_w.copy_within(a..a+w/2,b);
     }
   }
   net.ft_w.truncate(offset+n*w);
   net.feature_set=spec.with_threat_width(w);
   save(&net,&format!("t{w}"));
 }
 // 機能試験用: 全列を有効にし、新しい列が実際に結果を変えることも照合
 for (i,v) in net.l1_w.iter_mut().enumerate(){if i%768>=256{*v=noise(9) as f32/64.;}}
 save(&net,"active");
}
