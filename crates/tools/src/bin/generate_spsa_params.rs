use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use rshogi_core::search::SearchTuneParams;
use tools::spsa_param_mapping::{
    DEFAULT_SPSA_R_END, SPSA_PARAMS_FORMAT_HEADER, default_spsa_c_end,
};

#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about = "SearchTuneParams::option_specs() から SPSA .params を生成する"
)]
struct Cli {
    /// 出力先 .params ファイル
    #[arg(long)]
    output: PathBuf,
}

/// Fishtest 互換の c_end（最終摂動幅）。`(max - min) / 20` で最低 1。
fn c_end(min: i32, max: i32) -> i64 {
    default_spsa_c_end(min, max) as i64
}

/// Fishtest 互換の r_end（最終学習率係数）。固定 0.002。
fn r_end() -> f64 {
    DEFAULT_SPSA_R_END
}

fn format_float(value: f64) -> String {
    let mut rendered = format!("{value:.6}");
    while rendered.contains('.') && rendered.ends_with('0') {
        rendered.pop();
    }
    if rendered.ends_with('.') {
        rendered.pop();
    }
    rendered
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let file = File::create(&cli.output)
        .with_context(|| format!("failed to create {}", cli.output.display()))?;
    let mut writer = BufWriter::new(file);
    writeln!(writer, "{SPSA_PARAMS_FORMAT_HEADER}")?;

    for spec in SearchTuneParams::option_specs() {
        let c = c_end(spec.min, spec.max);
        let r = r_end();
        writeln!(
            writer,
            "{},int,{},{},{},{},{}",
            spec.usi_name,
            spec.default,
            spec.min,
            spec.max,
            c,
            format_float(r)
        )?;
    }
    writer.flush()?;
    Ok(())
}
