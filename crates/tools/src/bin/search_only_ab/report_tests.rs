fn fixture(options: &[&str]) -> Result<JsonReport> {
    let cli = Cli::try_parse_from(
        [
            "bench",
            "--baseline",
            "a",
            "--candidate",
            "b",
            "--positions",
            "p",
        ]
        .into_iter()
        .chain(options.iter().copied()),
    )?;
    let identity = |name: &str| binary_identity::BinaryIdentity {
        path: name.into(),
        sha256: name.repeat(64),
        size_bytes: 128,
    };
    let binaries = BinaryIdentities {
        baseline: identity("a"),
        candidate: identity("b"),
    };
    let system = SystemInfo {
        timestamp: "2000-01-01T00:00:00Z".into(),
        cpu_model: "cpu".into(),
        cpu_cores: 4,
        os: "os".into(),
        arch: "arch".into(),
    };
    let positions = vec![PositionCase {
        position_index: 1,
        name: "same-name".into(),
        position_cmd: "position startpos".into(),
    }];
    let mut samples = Vec::new();
    for (i, variant) in parse_pattern(&cli.pattern)?.into_iter().enumerate() {
        let mut sample = block_sample(1, 1, i + 1, variant, 200);
        if cli.search.dl_stats {
            let mut diagnostics = crate::dl::Diagnostics::default();
            let n = i + 1;
            diagnostics.read(&format!(
                "info string nn_calls {n} nn_positions {} cache_hits {n} memory_full {}",
                n * n,
                i == 3
            ))?;
            sample.info.dl = Some(diagnostics.finish()?);
        }
        samples.push(sample);
    }
    let summary = build_summary(&samples)?;
    Ok(JsonReport::new(&cli, binaries, system, positions, samples, summary))
}

#[test]
fn default_report_matches_pretty_json() -> Result<()> {
    #[cfg(unix)]
    let expected = include_str!("default_unix.json");
    #[cfg(windows)]
    let expected = include_str!("default_windows.json");
    let mut output = Vec::new();
    serde_json::to_writer_pretty(&mut output, &fixture(&[])?)?;
    assert_eq!(output, expected.as_bytes());
    Ok(())
}

#[test]
fn report_contains_run_and_weighted_variant_statistics() -> Result<()> {
    let report = serde_json::to_value(fixture(&["--nodes", "200", "--dl-stats"])?)?;
    let cli = &report["cli"];
    assert_eq!(cli["dl_stats"], true);
    assert_eq!(cli["nodes"], 200);
    assert!(cli.get("movetime_ms").is_none());
    let totals = |calls: u64, positions: u64, full: u64| {
        serde_json::json!({
            "nn_calls": calls, "nn_positions": positions, "cache_hits": calls,
            "memory_full_runs": full, "mean_batch": positions as f64 / calls as f64,
        })
    };
    for n in 1..=4 {
        assert_eq!(
            report["samples"][n - 1]["info"]["dl"],
            totals(n as u64, (n * n) as u64, u64::from(n == 4))
        );
    }
    assert_eq!(report["summary"]["baseline"]["dl"], totals(5, 17, 1));
    assert_eq!(report["summary"]["candidate"]["dl"], totals(5, 13, 0));
    Ok(())
}
