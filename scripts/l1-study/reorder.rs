use std::{fs,io::Cursor};
fn main(){
    let order=fs::read_to_string("sparse-data/order").unwrap();
    let p: Vec<usize>=order.split_whitespace().map(|s|s.parse().unwrap()).collect();
    let bytes=fs::read("sparse-data/ramu.bin").unwrap();
    let mut out=Vec::new();
    rshogi_core::nnue::net_bin_layout::permute_ft_columns(&mut Cursor::new(&bytes),&mut out,&p).unwrap();
    let mut inv=vec![0;p.len()];
    for (i,&j) in p.iter().enumerate(){inv[j]=i;}
    let mut restored=Vec::new();
    rshogi_core::nnue::net_bin_layout::permute_ft_columns(&mut Cursor::new(&out),&mut restored,&inv).unwrap();
    assert_eq!(bytes.as_slice()==restored.as_slice(),true);
    println!("ROUNDTRIP OK {}", bytes.len());
    fs::write("sparse-data/perm.bin",out).unwrap();
}
