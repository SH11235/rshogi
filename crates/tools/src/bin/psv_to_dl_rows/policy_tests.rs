use std::fs;
use std::io::Cursor;
use std::path::Path;

use sha2::{Digest, Sha256};
use tools::packed_sfen::pack_position;

use super::*;

fn model(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rshogi-dl/tests/fixtures")
        .join(name)
}

fn fixture() -> Result<Vec<u8>> {
    let mut position = Position::new();
    let mut bytes = Vec::new();
    for i in 0..27 {
        if i % 7 == 3 {
            position.set_sfen("8k/8G/8R/9/9/9/9/9/4K4 w - 1")?;
        } else if i % 2 == 1 {
            position
                .set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2")?;
        } else {
            position.set_hirate();
        }
        bytes.extend(
            PackedSfenValue {
                sfen: pack_position(&position),
                score: i * 10,
                move16: 0,
                game_ply: i as u16 + 1,
                game_result: (i % 3) as i8 - 1,
                padding: (i % 4) as u8,
            }
            .to_bytes(),
        );
    }
    Ok(bytes)
}

fn args(input: &Path) -> Result<Args> {
    let basic = model("basic-planes.onnx");
    let token = model("token-column.onnx");
    Ok(Args::try_parse_from([
        "psv_to_dl_rows",
        "--score-label=single",
        "--gpu-id=-1",
        "--with-ply",
        "--temperature=8192",
        "--batch-size=2",
        "--read-rows=5",
        "--start-record=1",
        "--model",
        basic.to_str().unwrap(),
        "--route",
        &format!("padding:1={}", token.display()),
        "--route",
        &format!("padding:2={}", basic.display()),
        input.to_str().unwrap(),
    ])?)
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn routed_stream_preserves_frames_archive_and_error_prefix() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let first = dir.path().join("a.psv");
    let second = dir.path().join("b.psv");
    let dump = dir.path().join("output.hcpe3");
    let mut bytes = fixture()?;
    fs::write(&first, &bytes)?;
    fs::write(&second, &bytes[..11 * 40])?;
    let mut args = args(&first)?;
    args.dump_hcpe3 = Some(dump.clone());
    let mut output = Vec::new();
    run(&args, Cursor::new([]), &mut output)?;
    assert_eq!(
        digest(&output),
        "f81b2b04d50dc379f3c4fa6b6e199dc84dbc76790e790f3e4f1a1e675dd5357f"
    );
    assert_eq!(
        digest(fs::read(&dump)?),
        "d9fbba97c348a41345abff89f52ae8de46e3116cf785ee695e202c542e6ae5bd"
    );
    let mut metadata = fs::read_to_string(dump.with_extension("hcpe3.json"))?;
    for path in [
        first.clone(),
        model("basic-planes.onnx").canonicalize()?,
        model("token-column.onnx").canonicalize()?,
    ] {
        metadata = metadata.replace(
            &serde_json::to_string(&path)?,
            &serde_json::to_string(&path.file_name().unwrap().to_str().unwrap())?,
        );
    }
    assert_eq!(
        digest(metadata),
        "a9410769b51c8f0ded8be7b4a4787e881e562060e99dbe9e0939cb63470c6488"
    );
    args.dump_hcpe3 = None;
    args.inputs.push(second);
    args.phase_timing = true;
    output.clear();
    run(&args, Cursor::new([]), &mut output)?;
    assert_eq!(
        digest(&output),
        "44535a53379efd20c79d514b8087c32a5456f00ae83bc4775444e4ed9421128c"
    );
    bytes[13 * 40 + 38] = 7;
    fs::write(&first, bytes)?;
    output.clear();
    let error = run(&args, Cursor::new([]), &mut output).unwrap_err();
    assert_eq!(format!("{error:#}"), "PSV 行 13: 不正な game_result: 7");
    assert_eq!(
        digest(output),
        "1d04a17de7ec505e788679a2197e186eda7c648f06d7b374325566cd88a0f7a7"
    );
    Ok(())
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn inference_and_pipe_errors_abort_pending_blocks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("rows.psv");
    fs::write(&input, fixture()?)?;
    let mut args = args(&input)?;
    let bad = dir.path().join("out-of-range.onnx");
    let mut data = fs::read(model("token-column.onnx"))?;
    // Gather が存在しない列を参照するよう、index の初期値だけを変える。
    let tag = b"index\x4a\x08";
    let index = data.windows(tag.len()).position(|w| w == tag).unwrap() + tag.len();
    data[index] = 255;
    fs::write(&bad, data)?;
    args.model.model = Some(bad);
    let mut output = Vec::new();
    let error = run(&args, Cursor::new([]), &mut output).unwrap_err();
    assert_eq!(error.to_string(), "PSV 行 4 を先頭とするバッチ推論");
    assert_eq!(output, POLICY_PLY_MAGIC);
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes == POLICY_PLY_MAGIC {
                Ok(bytes.len())
            } else {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    args.model.model = Some(model("basic-planes.onnx"));
    let error = run(&args, Cursor::new([]), Closed).unwrap_err();
    assert_eq!(error.downcast_ref::<io::Error>().unwrap().kind(), io::ErrorKind::BrokenPipe);
    Ok(())
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn stdin_writes_a_complete_block_before_requesting_more_input() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Input<'a> {
        first: Cursor<Vec<u8>>,
        written: &'a AtomicBool,
    }
    impl io::Read for Input<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.first.read(buf)?;
            if n == 0 && !self.written.load(Ordering::Acquire) {
                return Err(io::Error::other("出力前に次の入力を要求しました"));
            }
            Ok(n)
        }
    }
    struct Output<'a>(&'a AtomicBool);
    impl Write for Output<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes != POLICY_PLY_MAGIC {
                self.0.store(true, Ordering::Release);
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let written = AtomicBool::new(false);
    let mut args = args(Path::new("-"))?;
    args.start_record = 0;
    let mut first = fixture()?;
    first.truncate(5 * PackedSfenValue::SIZE);
    let input = BufReader::new(Input {
        first: Cursor::new(first),
        written: &written,
    });
    run(&args, input, Output(&written))?;
    assert!(written.load(Ordering::Acquire));
    Ok(())
}
