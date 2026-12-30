//! Builds `ethm-wasm` for the browser and reports the module size.

use std::{fs, io::Write, path::Path, process::Command};

use crate::{Result, root};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Also build this git ref and report the change against it.
    #[arg(long, value_name = "REF")]
    against: Option<String>,
}

pub(crate) fn run(args: &Args) -> Result {
    let size = build(&root(), "target")?;
    let mut report = format!("ethm_wasm.wasm: {} ({size} bytes)", kb(size));

    if let Some(base_ref) = &args.against {
        let checkout = root().join("target/wasm-size-base");
        let _ = git(&["worktree", "remove", "--force", &checkout.to_string_lossy()]);
        git(&[
            "worktree",
            "add",
            "--detach",
            &checkout.to_string_lossy(),
            base_ref,
        ])?;
        let base = build(&checkout, "target");
        git(&["worktree", "remove", "--force", &checkout.to_string_lossy()])?;
        let base = base?;
        let change = (size as f64 - base as f64) / base as f64 * 100.0;
        report += &format!(", {change:+.1}% against {} at {base_ref}", kb(base));
    }

    println!("{report}");
    if let Some(summary) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        writeln!(
            fs::OpenOptions::new().append(true).open(summary)?,
            "{report}"
        )?;
    }
    Ok(())
}

/// Builds the module in `checkout` and returns its size in bytes.
fn build(checkout: &Path, target_dir: &str) -> Result<u64> {
    let built = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--package",
            "ethm-wasm",
            "--profile",
            "wasm",
        ])
        .args([
            "--target",
            "wasm32-unknown-unknown",
            "--target-dir",
            target_dir,
        ])
        .current_dir(checkout)
        .status()?;
    if !built.success() {
        return Err(format!("ethm-wasm did not build in {}", checkout.display()).into());
    }
    let module = checkout
        .join(target_dir)
        .join("wasm32-unknown-unknown/wasm/ethm_wasm.wasm");
    Ok(fs::metadata(module)?.len())
}

fn git(args: &[&str]) -> Result {
    let ran = Command::new("git")
        .args(args)
        .current_dir(root())
        .output()?;
    if ran.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&ran.stderr).into())
    }
}

fn kb(bytes: u64) -> String {
    format!("{:.1} KB", bytes as f64 / 1024.0)
}
