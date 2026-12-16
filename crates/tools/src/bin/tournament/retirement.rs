use std::process::ExitStatus;

#[derive(Clone, Copy)]
pub(super) enum WorkerExit {
    Completed,
    Failed,
    RetiredAfterResult,
    RetiredAfterError,
}

pub(super) fn observed_ponder_exit_failure(
    was_reusable: bool,
    unforced_status: Option<ExitStatus>,
) -> bool {
    !was_reusable && unforced_status.is_some_and(is_unambiguous_abnormal_exit)
}

#[cfg(windows)]
const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;

fn is_unambiguous_abnormal_exit(status: ExitStatus) -> bool {
    #[cfg(windows)]
    if status.code() == Some(STATUS_CONTROL_C_EXIT.cast_signed()) {
        // 同じコンソールの子は親の Ctrl-C コールバックより先に終了できる。
        // この状態だけで、新しい退役時の run 失敗にはしない。
        return false;
    }

    !status.success()
}

impl WorkerExit {
    pub(super) fn invalidates_run(
        self,
        shutdown_failed: bool,
        ponder_exit_failed: bool,
        stopping: bool,
    ) -> bool {
        match self {
            Self::Completed => shutdown_failed,
            Self::RetiredAfterResult => ponder_exit_failed && !stopping,
            Self::RetiredAfterError | Self::Failed => false,
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn exit_code(code: u8) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(i32::from(code) << 8)
    }

    #[cfg(windows)]
    fn exit_code(code: u8) -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(u32::from(code))
    }

    #[test]
    fn a_nonzero_exit_after_successful_retirement_invalidates_the_run() {
        let observed = observed_ponder_exit_failure(false, Some(exit_code(7)));
        assert!(observed);
        // 以前の判定は Completed の異常しか扱わず、この結果を採用していた。
        assert!(WorkerExit::RetiredAfterResult.invalidates_run(true, observed, false));
    }

    #[test]
    fn clean_exit_forced_quit_and_other_engines_do_not_change_retirement() {
        for (reusable, status) in [
            (false, Some(exit_code(0))),
            (false, None),
            (true, Some(exit_code(7))),
        ] {
            let observed = observed_ponder_exit_failure(reusable, status);
            assert!(!observed);
            assert!(!WorkerExit::RetiredAfterResult.invalidates_run(true, observed, false));
        }
    }

    #[test]
    fn an_intentional_stop_and_an_already_failed_game_keep_their_policies() {
        assert!(!WorkerExit::RetiredAfterResult.invalidates_run(true, true, true));
        assert!(!WorkerExit::RetiredAfterError.invalidates_run(true, true, false));
        assert!(!WorkerExit::Failed.invalidates_run(true, true, false));
        assert!(WorkerExit::Completed.invalidates_run(true, false, true));
        assert!(!WorkerExit::Completed.invalidates_run(false, false, false));
    }

    #[cfg(windows)]
    #[test]
    fn windows_console_ctrl_c_is_not_retirement_failure_in_either_event_order() {
        use std::os::windows::process::ExitStatusExt;
        let status = ExitStatus::from_raw(STATUS_CONTROL_C_EXIT);
        assert!(!status.success());
        let observed = observed_ponder_exit_failure(false, Some(status));
        assert!(!observed);
        for stopping in [false, true] {
            assert!(!WorkerExit::RetiredAfterResult.invalidates_run(true, observed, stopping));
        }
        assert!(WorkerExit::Completed.invalidates_run(true, observed, false));
    }

    #[cfg(windows)]
    #[test]
    fn other_windows_status_codes_remain_retirement_failures() {
        use std::os::windows::process::ExitStatusExt;
        for code in [
            0xC000_0005,
            STATUS_CONTROL_C_EXIT - 1,
            STATUS_CONTROL_C_EXIT + 1,
        ] {
            let observed = observed_ponder_exit_failure(false, Some(ExitStatus::from_raw(code)));
            assert!(observed, "status {code:#x}");
            assert!(WorkerExit::RetiredAfterResult.invalidates_run(true, observed, false));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_observed_before_forced_termination_is_abnormal() {
        use std::os::unix::process::ExitStatusExt;
        // waitpid の合成値を使い、子プロセスを起動・終了させない。
        let observed = observed_ponder_exit_failure(false, Some(ExitStatus::from_raw(15)));
        assert!(WorkerExit::RetiredAfterResult.invalidates_run(true, observed, false));
    }
}
