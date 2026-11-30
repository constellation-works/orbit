//! Fake validation commands and their reports.

use std::fs;
use std::path::{Path, PathBuf};

/// The handed-off gate, run by path so a test can change what it does between runs while its
/// command, and so the kept record, stays the same.
pub(super) struct Gate {
    pub(super) script: PathBuf,
    pub(super) runs: PathBuf,
}

impl Gate {
    pub(super) fn new(sandbox: &Path) -> Self {
        let gate = Self {
            script: sandbox.join("affected-gate.sh"),
            runs: sandbox.join("affected-gate.runs"),
        };
        gate.executes();
        gate
    }

    /// The gate as the owner's configuration names it.
    pub(super) fn command(&self) -> String {
        format!("sh '{}'", self.script.display())
    }

    pub(super) fn set(&self, body: &str) {
        fs::write(
            &self.script,
            format!("echo ran >> '{}'\n{body}\n", self.runs.display()),
        )
        .unwrap();
    }

    /// Runs its tests and reports them, as `make ci-test-affected` does.
    pub(super) fn executes(&self) {
        self.set(&reported_tests(3));
    }

    pub(super) fn defers_with(&self, notice: String) {
        self.set(&format!("echo '{}' >&2\n{}", notice, reported_tests(3)));
    }

    pub(super) fn defers(&self) {
        self.defers_with(bwrap_notice());
    }

    pub(super) fn skips_seatbelt(&self) {
        self.defers_with(seatbelt_notice());
    }

    pub(super) fn denies_ps(&self) {
        self.defers_with(ps_notice());
    }

    /// Passes without reporting an executed test, as a lint gate does.
    pub(super) fn executes_nothing(&self) {
        self.set("echo lint-ok");
    }

    /// Fails wherever it runs, the base included.
    pub(super) fn fails(&self) {
        self.set(&format!(
            "{}\necho 'gate is red' >&2\nexit 3",
            reported_tests(3)
        ));
    }

    pub(super) fn runs(&self) -> usize {
        fs::read_to_string(&self.runs).map_or(0, |runs| runs.lines().count())
    }
}

pub(super) fn reported_tests(tests: u64) -> String {
    format!(
        "printf '{{\"schema_version\":1,\"selection\":{{\"packages\":[\"fixture\"]}},\
         \"tests_run\":{tests}}}' > \"$ORBIT_VALIDATION_SUMMARY\""
    )
}

pub(super) fn bwrap_notice() -> String {
    orbit_exec::bwrap_deferral_notice(
        "spawn_under_linux_bwrap",
        "bwrap: No permissions to create new namespace",
    )
}

pub(super) fn seatbelt_notice() -> String {
    orbit_exec::seatbelt_deferral_notice(
        "cli_ctrl_c_during_proc_spawn_reports_interrupt",
        "permissive profile exited with Some(71): sandbox-exec: sandbox_apply: Operation not \
         permitted",
    )
}

pub(super) fn ps_notice() -> String {
    orbit_common::test_env::ps_denied_deferral_notice(
        "run_observation::cancelling_owners_with_pre_change_ps_tokens_still_signals_them",
        "the sandbox denied running ps: Operation not permitted (os error 1)",
    )
}

pub(super) fn nextest_failures(tests: &[&str]) -> String {
    tests
        .iter()
        .enumerate()
        .map(|(index, test)| {
            format!(
                "        FAIL [   0.512s] ({}/{}) orbit-core::runtime {test}\n",
                index + 1,
                tests.len()
            )
        })
        .collect()
}
