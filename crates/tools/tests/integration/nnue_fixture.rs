use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};

pub(super) fn write_sparse_zero_halfkp(path: &std::path::Path) {
    const VERSION: u32 = 0x7AF3_2F16;
    const ARCH: &[u8] = b"Features=HalfKP(Friend)[125388->256x2],Network=AffineTransform[1<-32](ClippedReLU[32](AffineTransform[32<-32](ClippedReLU[32](AffineTransform[32<-512](InputSlice[512(0:512)])))))";
    const FILE_SIZE: u64 = 64_217_066;

    let mut file = OpenOptions::new().create(true).truncate(true).write(true).open(path).unwrap();
    file.set_len(FILE_SIZE).unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(&VERSION.to_le_bytes()).unwrap();
    file.write_all(&0u32.to_le_bytes()).unwrap();
    file.write_all(&(ARCH.len() as u32).to_le_bytes()).unwrap();
    file.write_all(ARCH).unwrap();
}
