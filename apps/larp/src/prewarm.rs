//! `larp prewarm`: makes the host pipelines of the title's earlier runs with
//! no title running, so the next start finds them on disk.
//!
//! One JSON object a line goes to stdout (`larp_hle::modules::d3d12x::prewarm`):
//! `status`, `progress`, `done`, or `error` (the log goes to stderr). The pack and
//! the warm index are flushed every couple of seconds, so ending the process
//! at any time keeps what was finished.

use std::io::Write;

use anyhow::Result;
use larp_hle::modules::d3d12x::{self, prewarm};

/// Reads the cache the title's runs left (the same folders as `larp run`),
/// and says one line of JSON: `--status-only` the counts (nothing compiled or
/// written; the bare host device is made to read the warm index, only when
/// there are listed creations); else progress lines while the pipelines are
/// made, and the summary.
/// The exit code is 1 when the pre-compile could not run (an `error` line says why).
pub fn run(
    status_only: bool,
    workers: Option<usize>,
    commit_reserve_gb: Option<u64>,
) -> Result<()> {
    let ended = match prepare().map_err(|e| format!("{e:#}")).and_then(|()| {
        if status_only {
            prewarm::status().map(|status| say(&prewarm::Event::Status(status)))
        } else {
            prewarm::run(
                &prewarm::Options {
                    workers,
                    commit_reserve_gb,
                },
                say,
            )
            .map(drop)
        }
    }) {
        Ok(()) => return Ok(()),
        Err(message) => message,
    };
    say(&prewarm::Event::Error(ended));
    std::process::exit(1);
}

/// What `larp run` sets up before the title starts, as far as pipelines go.
fn prepare() -> Result<()> {
    let cfg = larp_core::Config::load()?;
    d3d12x::use_early_pipeline_seed(larp_game::early_pipelines::default_seed());
    d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // The build stamp of the warm index includes our replacement shaders.
    d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    Ok(())
}

/// One event as a line on stdout.
fn say(event: &prewarm::Event) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", event.to_json());
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::Cli;
    use crate::Command;

    fn parse(args: &[&str]) -> Command {
        Cli::try_parse_from(std::iter::once("larp").chain(args.iter().copied()))
            .unwrap()
            .command
    }

    #[test]
    fn prewarm_with_no_options_uses_the_defaults() {
        let Command::Prewarm {
            status_only,
            workers,
            commit_reserve_gb,
        } = parse(&["prewarm"])
        else {
            panic!("not prewarm")
        };
        assert!(!status_only);
        assert_eq!((workers, commit_reserve_gb), (None, None));
    }

    #[test]
    fn prewarm_reads_its_three_options() {
        let Command::Prewarm {
            status_only,
            workers,
            commit_reserve_gb,
        } = parse(&[
            "prewarm",
            "--status-only",
            "--workers",
            "6",
            "--commit-reserve-gb",
            "8",
        ])
        else {
            panic!("not prewarm")
        };
        assert!(status_only);
        assert_eq!((workers, commit_reserve_gb), (Some(6), Some(8)));
    }

    #[test]
    fn prewarm_refuses_a_workers_value_that_is_no_number() {
        assert!(Cli::try_parse_from(["larp", "prewarm", "--workers", "many"]).is_err());
    }
}
