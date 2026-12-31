//! Реализация `smartbox_q2_core::Shell` поверх Shizuku: argv запускается
//! без shell-строки, поэтому правила политики те же, что у ADB-эталона.

use smartbox_q2_core::model::{CommandResult, Shell};
use smartbox_q2_core::{Q2Error, Result};

use crate::android_api::AndroidApi;

const COMMAND_TIMEOUT_MS: i64 = 20_000;

pub struct ShizukuShell {
    api: AndroidApi,
}

impl ShizukuShell {
    pub fn new(api: AndroidApi) -> Self {
        Self { api }
    }
}

impl Shell for ShizukuShell {
    fn shell(&self, args: &[&str], check: bool) -> Result<CommandResult> {
        if args.is_empty() {
            return Err(Q2Error::adb("Пустая команда shell"));
        }
        let output = self
            .api
            .shizuku_exec(args, COMMAND_TIMEOUT_MS)
            .map_err(|error| Q2Error::adb(format!("Shizuku: {error}")))?;
        let result = CommandResult {
            returncode: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
        };
        if check && result.returncode != 0 {
            let detail = if result.stderr.is_empty() {
                result.stdout.clone()
            } else {
                result.stderr.clone()
            };
            return Err(Q2Error::adb(format!(
                "Команда {} завершилась с кодом {}: {}",
                args.join(" "),
                result.returncode,
                detail
            )));
        }
        Ok(result)
    }
}
