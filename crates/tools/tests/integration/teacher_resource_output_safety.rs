use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn resources(dir: &Path) -> [PathBuf; 4] {
    let paths =
        ["input.hcpe", "model.nnue", "progress.bin", "search.params"].map(|name| dir.join(name));
    for (index, path) in paths.iter().enumerate() {
        fs::write(path, vec![index as u8 + 1; 38]).unwrap();
    }
    paths
}

fn assert_guard_rejects(command: &mut Command, preserved: &[&Path]) {
    let original: Vec<_> = preserved.iter().map(|path| fs::read(path).unwrap()).collect();
    let result = command.output().unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success(), "unexpected success: {error}");
    assert!(
        error.contains("Output path resolves to input file"),
        "path guard did not reject before resource loading: {error}"
    );
    for (path, expected) in preserved.iter().zip(original) {
        assert_eq!(fs::read(path).unwrap(), expected, "changed {}", path.display());
    }
}

#[test]
fn yardstick_rejects_every_nnue_resource_hardlink_without_changes() {
    for resource_index in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        let paths = resources(dir.path());
        let output = dir.path().join("output.jsonl");
        fs::hard_link(&paths[resource_index], &output).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_yardstick_label"));
        command
            .arg("--in")
            .arg(&paths[0])
            .arg("--nnue")
            .arg(&paths[1])
            .arg("--ls-progress-coeff")
            .arg(&paths[2])
            .arg("--spsa-params")
            .arg(&paths[3])
            .arg("--out")
            .arg(output);
        assert_guard_rejects(&mut command, &paths.iter().map(PathBuf::as_path).collect::<Vec<_>>());
    }
}
