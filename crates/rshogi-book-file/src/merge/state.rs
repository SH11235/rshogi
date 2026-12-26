//! 元値の定跡に、版・千日手評価値・伝播結果の SHA-256・ここまでの SHA-256 を付ける。
//! 同じ形式にしておくと、部分伝播でも既存の索引と位置指定読み取りが使える。
use super::*;
use sha2::{Digest, Sha256};
use std::io;

const MAGIC: &[u8; 8] = b"RSHBOOK1";
const FOOTER: usize = 8 + 4 + 32 + 32;

pub(super) struct Payload<'a> {
    source: &'a dyn ReadAt,
    len: u64,
}

impl ReadAt for Payload<'_> {
    fn size(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if offset.checked_add(buf.len() as u64).is_none_or(|end| end > self.len) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.source.read_at(offset, buf)
    }
}

pub(super) struct DigestWriter<'a> {
    out: &'a mut dyn Write,
    hash: Sha256,
}

impl Write for DigestWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.out.write(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl<'a> DigestWriter<'a> {
    pub fn new(out: &'a mut dyn Write) -> Self {
        Self {
            out,
            hash: Sha256::new(),
        }
    }
    pub fn digest(self) -> [u8; 32] {
        self.hash.finalize().into()
    }
    pub fn finish(mut self, draw: i32, book: [u8; 32]) -> Result<()> {
        self.write_all(MAGIC)?;
        self.write_all(&draw.to_le_bytes())?;
        self.write_all(&book)?;
        self.out.write_all(&self.hash.finalize())?;
        Ok(())
    }
}

fn digest(source: &dyn ReadAt, len: u64, obs: &mut Observer<'_>) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    let mut at = 0;
    while at < len {
        report(obs, Phase::Read, 0, 0)?;
        let n = (len - at).min(buf.len() as u64) as usize;
        source.read_at(at, &mut buf[..n])?;
        hash.update(&buf[..n]);
        at += n as u64;
    }
    Ok(hash.finalize().into())
}

/// 元値と伝播結果を分けて編集する。入力はセッション終了まで変更しないこと。
pub struct MergeSession<'a, S> {
    pub(super) book: &'a BookFile<S>,
    pub(super) original: Option<BookFile<Payload<'a>>>,
    draw: Option<i32>,
}

impl<'a, S: ReadAt> MergeSession<'a, S> {
    /// 既存形式から開始する。現在の値を元値として採用し、初回は全体を解く。
    pub fn new(book: &'a BookFile<S>) -> Self {
        Self {
            book,
            original: None,
            draw: None,
        }
    }

    /// 前回の出力の組を検証して開く。取り違え・破損はエラー。
    pub fn resume(
        book: &'a BookFile<S>,
        state: &'a dyn ReadAt,
        obs: &mut Observer<'_>,
    ) -> Result<Self> {
        let invalid =
            || Error::Format("合流用の元値ファイルが壊れているか定跡と一致しません".into());
        let len = state.size().checked_sub(FOOTER as u64).ok_or_else(invalid)?;
        let mut footer = [0; FOOTER];
        state.read_at(len, &mut footer)?;
        if &footer[..8] != MAGIC
            || digest(state, state.size() - 32, obs)? != footer[44..]
            || digest(book.source(), book.size(), obs)? != footer[12..44]
        {
            return Err(invalid());
        }
        let draw = i32::from_le_bytes(footer[8..12].try_into().map_err(|_| invalid())?);
        let mut original = BookFile::open(Payload { source: state, len })?;
        // 先頭行から推定する列数・改行は、元値側で欠損を明記すると変わり得る。
        if original.format() != book.format()
            && !matches!((original.format(), book.format()), (Format::Db(_), Format::Db(_)))
        {
            return Err(invalid());
        }
        original.build_index(obs)?;
        Ok(Self {
            book,
            original: Some(original),
            draw: Some(draw),
        })
    }

    /// 検証済みの千日手評価値。既存形式から始めたときは None。
    pub fn draw_value(&self) -> Option<i32> {
        self.draw
    }

    fn check(&self, draw: i32) -> Result<()> {
        if self.draw != Some(draw) {
            return Err(Error::NotPropagated("同じ千日手評価値の元値ファイルが必要です".into()));
        }
        Ok(())
    }

    /// 検証済みの定跡への部分伝播を試す。
    pub fn preview(
        &self,
        layer: &Layer,
        draw: i32,
        limit: usize,
        obs: &mut Observer<'_>,
    ) -> Result<Outcome<Preview>> {
        self.check(draw)?;
        partial::preview_session(self, layer, draw, limit, obs)
    }

    /// 伝播結果と次回用の元値を順に書く。成功時だけ両方を保存すること。
    pub fn merge(
        &self,
        layer: &Layer,
        draw: i32,
        method: Method,
        (out, state): (&mut dyn Write, &mut dyn Write),
        obs: &mut Observer<'_>,
    ) -> Result<Outcome<Summary>> {
        if matches!(method, Method::Partial { .. }) {
            self.check(draw)?;
        }
        self.run(layer, draw, method, out, Some(state), obs)
    }
}
