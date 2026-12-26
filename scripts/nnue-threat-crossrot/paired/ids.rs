use shogi_features::{FeatureSet,ThreatProfile,BucketSpec};
use shogi_format::PackedSfenValue;
fn main(){
    let spec=FeatureSet::HalfKaHmMerged.spec().with_threat_profile(ThreatProfile::Full);
    let buckets:BucketSpec="ownking:2/3/7+oppking:2/3/7".parse().unwrap();
    for raw in std::fs::read("test.psv").unwrap().chunks_exact(40){
        let mut r=PackedSfenValue::default();
        r.as_bytes_mut().copy_from_slice(raw);
        let b=r.decode();
        let (mut a,mut c)=([-1;512],[-1;512]);
        let n=spec.extract_active_features(&b,&mut a,&mut c);
        println!("[{}, {:?}, {:?}]",buckets.bucket_board(&b),&a[..n],&c[..n]);
    }
}
