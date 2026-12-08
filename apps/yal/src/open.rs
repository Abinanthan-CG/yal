//! Running the row the user chose.

use std::sync::Arc;

use tc_commands::catalog::display_name;
use tc_commands::model::CustomCommand;
use tc_commands::runner::{is_command_not_found, ShellRunner};
use tc_core::CommandId;
use tc_platform::Clipboard;
use tc_platform_win::window_control::WindowCommands;
use tc_windows::command::WindowCommandId;

use crate::launcher::{LauncherState, CALCULATOR_PREFIX, FILE_PREFIX};
use crate::win_settings::{self, WIN_SETTING_PREFIX};

pub struct Runner {
    launcher: Arc<LauncherState>,
    windows: Option<Arc<WindowCommands>>,
    quit: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Runner {
    pub fn new(launcher: Arc<LauncherState>) -> Self {
        Self {
            launcher,
            windows: None,
            quit: None,
        }
    }

    pub fn with_windows(mut self, windows: Arc<WindowCommands>) -> Self {
        self.windows = Some(windows);
        self
    }

    pub fn with_quit(mut self, quit: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.quit = Some(quit);
        self
    }

    pub fn open_with_feedback(
        &self,
        id: &str,
        query: &str,
        confirmed: bool,
    ) -> Result<Option<String>, String> {
        if let Some(action) = LauncherState::system_action_of(id) {
            if action.confirmation() != tc_core::SystemActionConfirmation::None && !confirmed {
                return Err(format!("`{}` has to be confirmed", action.english_name()));
            }
            tc_platform_win::run(action)?;
            return Ok(None);
        }
        if let Some(command) = LauncherState::window_command_of(id) {
            return match command {
                WindowCommandId::AlwaysOnTop => {
                    let handle = tc_platform_win::window_control::last_foreground()
                        .ok_or_else(|| "there is no window to move".to_string())?;
                    let on_top =
                        tc_platform_win::toggle_always_on_top(handle).map_err(|e| e.to_string())?;
                    Ok(Some(
                        if on_top {
                            "Always on Top: ON"
                        } else {
                            "Always on Top: OFF"
                        }
                        .to_string(),
                    ))
                }
                WindowCommandId::PreviousSpace | WindowCommandId::NextSpace => {
                    let next = command == WindowCommandId::NextSpace;
                    tc_platform_win::switch_virtual_desktop(next).map_err(|e| e.to_string())?;
                    Ok(Some(
                        if next {
                            "Next Desktop"
                        } else {
                            "Previous Desktop"
                        }
                        .to_string(),
                    ))
                }
                _ => {
                    let commands = self
                        .windows
                        .as_ref()
                        .ok_or_else(|| "window management is not on".to_string())?;
                    let handle = tc_platform_win::window_control::last_foreground()
                        .ok_or_else(|| "there is no window to move".to_string())?;
                    commands.run(handle, command).map_err(|e| e.to_string())?;
                    Ok(Some(command.english_name().to_string()))
                }
            };
        }
        if let Some(text) = id.strip_prefix(CALCULATOR_PREFIX) {
            tc_platform_win::clipboard().write_text(text)?;
            return Ok(None);
        }
        if let Some(path) = id.strip_prefix(FILE_PREFIX) {
            tc_platform_win::open(path)?;
            return Ok(None);
        }
        if let Some(setting_id) = id.strip_prefix(WIN_SETTING_PREFIX) {
            let item = win_settings::find_by_id(setting_id)
                .ok_or_else(|| format!("`{id}` is not a known Windows setting"))?;
            win_settings::launch(item.target)?;
            return Ok(None);
        }
        if let Some(command) = LauncherState::command_of(id) {
            self.run_built_in(command)?;
            return Ok(None);
        }
        if let Some(command) = self.launcher.custom_command_of(id).cloned() {
            run_custom(&command, &[])?;
            return Ok(None);
        }
        let (target, _) = self
            .launcher
            .target_of(id)
            .ok_or_else(|| format!("`{id}` is not a result the launcher knows"))?;
        tc_platform_win::open(&target)?;
        self.launcher.remember(id, query);
        Ok(None)
    }

    fn run_built_in(&self, command: CommandId) -> Result<(), String> {
        match command {
            CommandId::Quit => {
                if let Some(quit) = self.quit.as_ref() {
                    quit();
                }
                Ok(())
            }
            CommandId::Support => tc_platform_win::open(tc_core::SUPPORT_URL),
            other => Err(format!(
                "`{}` is not in this build yet",
                display_name(other)
            )),
        }
    }
}

pub fn run_custom(command: &CustomCommand, values: &[String]) -> Result<String, String> {
    let values = command
        .positional_values(values)
        .ok_or_else(|| "this command needs a value for every required field".to_string())?;
    let plan = command
        .shell
        .plan(
            &command.command,
            &values,
            command.loads_shell_environment,
            command.working_directory.as_deref(),
        )
        .map_err(|error| error.to_string())?;
    let mut running = ShellRunner::spawn(&plan).map_err(|error| error.to_string())?;
    let outcome = running.wait();
    if outcome.succeeded() {
        return Ok(outcome.success_message(&command.name));
    }
    if is_command_not_found(&outcome.stderr) && !command.loads_shell_environment {
        return Err(format!(
            "`{}` was not found. The shell's own configuration was not read. \
             Turn on Load shell environment in the command's editor, or use the \
             full path to the program.",
            command.name
        ));
    }
    let message = outcome.failure_message();
    Err(if message.is_empty() {
        format!("`{}` failed with code {}", command.name, outcome.status)
    } else {
        message
    })
}
