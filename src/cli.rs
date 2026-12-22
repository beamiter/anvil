//! Small dependency-free command-line contract for launching and diagnosing
//! anvil. Parsing stays independent of GTK so `--help`, `--version`, and
//! `--doctor` remain fast and usable on headless machines.

use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Block,
    Vte,
    Unified,
    Chat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReportFormat {
    Human,
    Json,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaunchOptions {
    pub(crate) working_directory: Option<PathBuf>,
    pub(crate) execute: Option<Vec<String>>,
    pub(crate) no_restore: bool,
    pub(crate) safe_mode: bool,
    pub(crate) mode: Option<Mode>,
    /// Open the native Vim9 workbench instead of restoring terminal tabs.
    pub(crate) ide: bool,
    /// Launch a fresh Shell window with ordinary in-terminal Vim.
    pub(crate) terminal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellIntegration {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Run(LaunchOptions),
    Help,
    Version,
    Doctor(ReportFormat),
    CheckConfig(Option<PathBuf>, ReportFormat),
    RestoreConfigBackup,
    ConfigPath,
    InitConfig,
    PrintDefaultConfig,
    PrintShellIntegration(ShellIntegration),
    PrintCompletion(ShellIntegration),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedArgs {
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) command: Command,
}

fn set_utility(utility: &mut Option<Command>, command: Command) -> Result<(), String> {
    if utility.is_some() {
        return Err("only one utility command may be used at a time".to_string());
    }
    *utility = Some(command);
    Ok(())
}

fn parse_mode(value: &str) -> Result<Mode, String> {
    match value.to_ascii_lowercase().as_str() {
        "block" => Ok(Mode::Block),
        "shell" | "vte" => Ok(Mode::Vte),
        "unified" => Ok(Mode::Unified),
        "chat" => Ok(Mode::Chat),
        _ => Err(format!(
            "invalid terminal mode '{value}' (use shell, block, unified or chat)"
        )),
    }
}

fn parse_shell(value: &str) -> Result<ShellIntegration, String> {
    match value.to_ascii_lowercase().as_str() {
        "bash" => Ok(ShellIntegration::Bash),
        "zsh" => Ok(ShellIntegration::Zsh),
        "fish" => Ok(ShellIntegration::Fish),
        "powershell" | "pwsh" | "ps1" => Ok(ShellIntegration::PowerShell),
        _ => Err(format!(
            "unsupported shell '{value}' (use bash, zsh, fish, or pwsh)"
        )),
    }
}

pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<ParsedArgs, String> {
    let args: Vec<OsString> = args.into_iter().collect();
    let mut config_path = None;
    let mut utility = None;
    let mut launch = LaunchOptions::default();
    // Only standalone --ide and --terminal launches can quote a literal
    // path with --. Elsewhere -- still starts the child command.
    if let [flag, separator, path] = args.as_slice() {
        if flag == "--ide" && separator == "--" && !path.is_empty() {
            launch.ide = true;
            launch.working_directory = Some(path.into());
            return Ok(ParsedArgs {
                config_path,
                command: Command::Run(launch),
            });
        }
    }
    if args.first().is_some_and(|flag| flag == "--terminal") {
        let directory = match &args[1..] {
            [] => PathBuf::from("."),
            [path] if !path.is_empty() && !path.as_encoded_bytes().starts_with(b"-") => path.into(),
            [separator, path] if separator == "--" && !path.is_empty() => path.into(),
            _ => return Err("Use --terminal [--] [DIRECTORY] without other options.".into()),
        };
        launch.working_directory = Some(directory);
        launch.terminal = true;
        launch.mode = Some(Mode::Vte);
        launch.no_restore = true;
        return Ok(ParsedArgs {
            config_path,
            command: Command::Run(launch),
        });
    }
    let mut report_json = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let option = arg
            .to_str()
            .ok_or_else(|| "options must be valid UTF-8".to_string())?;
        match option {
            "-h" | "--help" => set_utility(&mut utility, Command::Help)?,
            "-V" | "--version" => set_utility(&mut utility, Command::Version)?,
            "--doctor" => set_utility(&mut utility, Command::Doctor(ReportFormat::Human))?,
            "--check-config" => {
                let path = args.get(index + 1).and_then(|next| {
                    (!next.to_string_lossy().starts_with('-')).then(|| PathBuf::from(next))
                });
                if path.is_some() {
                    index += 1;
                }
                set_utility(
                    &mut utility,
                    Command::CheckConfig(path, ReportFormat::Human),
                )?;
            }
            "--restore-config-backup" => set_utility(&mut utility, Command::RestoreConfigBackup)?,
            "--config-path" | "--print-config-path" => {
                set_utility(&mut utility, Command::ConfigPath)?
            }
            "--init-config" => set_utility(&mut utility, Command::InitConfig)?,
            "--print-default-config" => set_utility(&mut utility, Command::PrintDefaultConfig)?,
            "--shell-integration" => {
                index += 1;
                let shell = args
                    .get(index)
                    .ok_or_else(|| "--shell-integration requires a shell".to_string())?
                    .to_str()
                    .ok_or_else(|| "shell name must be valid UTF-8".to_string())?;
                set_utility(
                    &mut utility,
                    Command::PrintShellIntegration(parse_shell(shell)?),
                )?;
            }
            "--generate-completion" | "--completion" => {
                index += 1;
                let shell = args
                    .get(index)
                    .ok_or_else(|| format!("{option} requires a shell"))?
                    .to_str()
                    .ok_or_else(|| "shell name must be valid UTF-8".to_string())?;
                set_utility(&mut utility, Command::PrintCompletion(parse_shell(shell)?))?;
            }
            "--json" => report_json = true,
            "-c" | "--config" => {
                index += 1;
                let path = args
                    .get(index)
                    .ok_or_else(|| format!("{option} requires a path"))?;
                if path.to_string_lossy().starts_with('-') {
                    return Err(format!("{option} requires a path"));
                }
                config_path = Some(PathBuf::from(path));
            }
            "--no-restore" => launch.no_restore = true,
            "--ide" => launch.ide = true,
            "--safe-mode" => {
                launch.safe_mode = true;
                launch.no_restore = true;
            }
            "-d" | "--working-directory" => {
                index += 1;
                let path = args
                    .get(index)
                    .ok_or_else(|| "--working-directory requires a path".to_string())?;
                launch.working_directory = Some(PathBuf::from(path));
            }
            "--mode" => {
                index += 1;
                let mode = args
                    .get(index)
                    .and_then(|value| value.to_str())
                    .ok_or_else(|| "--mode requires shell, block, unified or chat".to_string())?;
                launch.mode = Some(parse_mode(mode)?);
            }
            "-e" | "--execute" | "--" => {
                let command = args[index + 1..]
                    .iter()
                    .map(|arg| {
                        arg.clone().into_string().map_err(|_| {
                            "command arguments must be valid UTF-8 in this release".to_string()
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if command.is_empty() {
                    return Err(format!("{} requires a command", arg.to_string_lossy()));
                }
                launch.execute = Some(command);
                break;
            }
            _ if option.starts_with("--config=") => {
                let value = option.strip_prefix("--config=").unwrap();
                if value.is_empty() {
                    return Err("--config requires a path".to_string());
                }
                config_path = Some(PathBuf::from(value));
            }
            _ if option.starts_with("--check-config=") => {
                let value = option.strip_prefix("--check-config=").unwrap();
                if value.is_empty() {
                    return Err("--check-config requires a non-empty path".to_string());
                }
                set_utility(
                    &mut utility,
                    Command::CheckConfig(Some(PathBuf::from(value)), ReportFormat::Human),
                )?;
            }
            _ if option.starts_with("--shell-integration=") => {
                set_utility(
                    &mut utility,
                    Command::PrintShellIntegration(parse_shell(
                        option.strip_prefix("--shell-integration=").unwrap(),
                    )?),
                )?;
            }
            _ if option.starts_with("--generate-completion=") => {
                set_utility(
                    &mut utility,
                    Command::PrintCompletion(parse_shell(
                        option.strip_prefix("--generate-completion=").unwrap(),
                    )?),
                )?;
            }
            _ if option.starts_with("--completion=") => {
                set_utility(
                    &mut utility,
                    Command::PrintCompletion(parse_shell(
                        option.strip_prefix("--completion=").unwrap(),
                    )?),
                )?;
            }
            _ if option.starts_with("--mode=") => {
                launch.mode = Some(parse_mode(option.strip_prefix("--mode=").unwrap())?);
            }
            _ if option.starts_with("--working-directory=") => {
                let value = option.strip_prefix("--working-directory=").unwrap();
                if value.is_empty() {
                    return Err("--working-directory requires a path".to_string());
                }
                launch.working_directory = Some(PathBuf::from(value));
            }
            _ if option.starts_with('-') => {
                return Err(format!("unknown option '{option}'"));
            }
            _ => {
                if launch.working_directory.is_some() {
                    return Err("only one working directory may be specified".to_string());
                }
                launch.working_directory = Some(PathBuf::from(arg));
            }
        }
        index += 1;
    }

    // Keep the check utility tolerant of `--json` before its optional path (or
    // even a path before the utility) without treating that path as a GUI cwd.
    if let Some(Command::CheckConfig(path @ None, _)) = utility.as_mut() {
        if launch.execute.is_none()
            && !launch.no_restore
            && !launch.safe_mode
            && launch.mode.is_none()
        {
            *path = launch.working_directory.take();
        }
    }

    if report_json {
        utility = match utility.take() {
            Some(Command::Doctor(_)) => Some(Command::Doctor(ReportFormat::Json)),
            Some(Command::CheckConfig(path, _)) => {
                Some(Command::CheckConfig(path, ReportFormat::Json))
            }
            Some(_) => {
                return Err("--json is only valid with --doctor or --check-config".to_string());
            }
            None => return Err("--json requires --doctor or --check-config".to_string()),
        };
    }

    if utility.is_some() && launch != LaunchOptions::default() {
        return Err("launch options cannot be combined with a utility command".to_string());
    }

    if launch.safe_mode {
        if launch.mode.is_some() {
            return Err("--safe-mode cannot be combined with --mode".to_string());
        }
        if launch.execute.is_some() {
            return Err("--safe-mode cannot be combined with --execute".to_string());
        }
    }
    if launch.ide && (launch.execute.is_some() || launch.mode.is_some() || launch.safe_mode) {
        return Err("--ide cannot be combined with --execute, --mode, or --safe-mode".into());
    }

    Ok(ParsedArgs {
        config_path,
        command: utility.unwrap_or(Command::Run(launch)),
    })
}

pub(crate) const HELP: &str = r#"anvil — a Block-first terminal workspace

Usage:
  anvil [OPTIONS] [DIRECTORY]
  anvil --ide [--] [DIRECTORY|FILE]
  anvil --terminal [--] [DIRECTORY]
  anvil [OPTIONS] --execute COMMAND [ARG...]

Global options:
  -c, --config PATH           Use an alternate config file for this process

Launch options:
  -d, --working-directory PATH Start in PATH (directory, or file with --ide)
  -e, --execute COMMAND ...    Run a command instead of the configured shell
      --ide                   Open the native Vim9 IDE for a directory or file
      --terminal              Start a fresh Shell with Vim in the terminal
      --mode shell|block|unified|chat
                               Override the terminal backend for this window
      --no-restore             Start a fresh workspace
      --safe-mode              Use isolated VTE defaults without restore or persistence

Utilities:
      --doctor [--json]        Check configuration and runtime dependencies
      --check-config [PATH] [--json]
                               Validate keys, types, ranges, colors, and shortcuts
      --restore-config-backup  Restore the newest valid rotating config backup
      --config-path            Print the active configuration file path
      --init-config            Create a documented config without overwriting one
      --print-default-config   Print the bundled example configuration
      --shell-integration SH   Print integration for bash, zsh, fish, or pwsh
      --generate-completion SH Print CLI completion for bash, zsh, fish, or pwsh
  -h, --help                   Show this help
  -V, --version                Show the version

Examples:
  anvil ~/project
  anvil --ide ~/project
  anvil --terminal ~/project
  anvil --ide ~/project/src/main.rs
  anvil --mode block --no-restore
  anvil --safe-mode
  anvil --doctor --json
  anvil --check-config
  anvil --check-config ~/custom-anvil.toml --json
  anvil --config ~/custom-anvil.toml --config-path
  anvil --restore-config-backup
  anvil -d /tmp -e bash -lc 'printf "hello\\n"'
  source <(anvil --shell-integration bash)
  source <(anvil --generate-completion bash)

ANVIL_CONFIG provides the same process-local config-path override as --config.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<ParsedArgs, String> {
        parse(args.iter().map(OsString::from))
    }

    fn parse_command(args: &[&str]) -> Result<Command, String> {
        parse_strs(args).map(|parsed| parsed.command)
    }

    #[test]
    fn terminal_choices_accept_the_same_names_as_settings() {
        for (label, expected) in [
            ("Shell", Mode::Vte),
            ("Block", Mode::Block),
            ("Unified", Mode::Unified),
            ("Chat", Mode::Chat),
            ("vte", Mode::Vte),
        ] {
            assert_eq!(parse_mode(label).unwrap(), expected);
        }
    }

    #[test]
    fn parses_launch_options_and_execute_remainder() {
        let command = parse_command(&[
            "--mode", "block", "-d", "/tmp", "-e", "bash", "-lc", "echo hi",
        ])
        .unwrap();
        assert_eq!(
            command,
            Command::Run(LaunchOptions {
                working_directory: Some(PathBuf::from("/tmp")),
                execute: Some(vec!["bash".into(), "-lc".into(), "echo hi".into()]),
                no_restore: false,
                safe_mode: false,
                mode: Some(Mode::Block),
                ide: false,
                terminal: false,
            })
        );
    }

    #[test]
    fn parses_chat_backend_override_case_insensitively() {
        for spelling in ["chat", "CHAT", "Chat"] {
            let Command::Run(options) = parse_command(&["--mode", spelling]).unwrap() else {
                panic!("expected run")
            };
            assert_eq!(options.mode, Some(Mode::Chat));
        }
    }

    #[test]
    fn parses_unified_backend_override() {
        let Command::Run(options) = parse_command(&["--mode", "unified"]).unwrap() else {
            panic!("expected run")
        };
        assert_eq!(options.mode, Some(Mode::Unified));
    }

    #[test]
    fn terminal_launch_is_fresh_and_treats_the_target_as_a_directory() {
        for (args, directory) in [
            (vec!["--terminal"], Some(".")),
            (vec!["--terminal", "my project"], Some("my project")),
            (vec!["--terminal", "--", "-mydir"], Some("-mydir")),
        ] {
            let Command::Run(launch) = parse_command(&args).unwrap() else {
                panic!("expected terminal launch");
            };
            assert!(launch.terminal && launch.no_restore);
            assert!(!launch.ide && !launch.safe_mode && launch.execute.is_none());
            assert_eq!(launch.mode, Some(Mode::Vte));
            assert_eq!(launch.working_directory, directory.map(PathBuf::from));
        }
        for args in [
            vec!["--terminal", "--ide"],
            vec!["--terminal", "--no-restore"],
            vec!["--terminal", "--terminal"],
            vec!["--terminal", ""],
            vec!["--mode=shell", "--terminal"],
            vec!["--terminal", "--safe-mode"],
            vec!["--terminal", "--doctor"],
            vec!["--terminal", "-e", "bash"],
            vec!["--terminal", "one", "two"],
            vec!["--terminal", "--"],
            vec!["--terminal", "--", "one", "two"],
        ] {
            assert!(parse_command(&args).is_err(), "accepted {args:?}");
        }
        // The ordinary command boundary still passes subsequent flags through.
        let Command::Run(launch) = parse_command(&["--", "echo", "--terminal"]).unwrap() else {
            panic!("expected command launch");
        };
        assert!(!launch.terminal);
        assert_eq!(launch.execute.unwrap(), ["echo", "--terminal"]);
    }

    #[test]
    fn ide_can_open_a_filename_that_matches_a_launch_flag() {
        let Command::Run(launch) = parse_command(&["--ide", "--", "--terminal"]).unwrap() else {
            panic!("expected IDE launch");
        };
        assert!(launch.ide && !launch.terminal);
        assert_eq!(launch.working_directory, Some("--terminal".into()));
        assert!(launch.execute.is_none());
    }

    #[test]
    fn vim9_ide_launch_preserves_project_path_and_rejects_shell_modes() {
        let Command::Run(options) = parse_command(&["--ide", "project with spaces"]).unwrap()
        else {
            panic!("expected Vim9 IDE launch");
        };
        assert!(options.ide);
        assert_eq!(
            options.working_directory,
            Some(PathBuf::from("project with spaces"))
        );
        assert!(options.execute.is_none());
        for args in [
            vec!["--ide", "--"],
            vec!["--ide", "--", "a", "b"],
            vec!["--ide", "--execute", "bash"],
            vec!["--ide", "--mode", "unified"],
            vec!["--ide", "--safe-mode"],
            vec!["--ide", "--doctor"],
        ] {
            assert!(
                parse_command(&args).is_err(),
                "accepted conflicting flags: {args:?}"
            );
        }
    }

    #[test]
    fn positional_argument_is_working_directory() {
        let Command::Run(options) = parse_command(&["~/project"]).unwrap() else {
            panic!("expected run")
        };
        assert_eq!(options.working_directory, Some(PathBuf::from("~/project")));
    }

    #[test]
    fn parses_shell_integration_alias() {
        assert_eq!(
            parse_command(&["--shell-integration", "pwsh"]).unwrap(),
            Command::PrintShellIntegration(ShellIntegration::PowerShell)
        );
    }

    #[test]
    fn parses_completion_utility_and_alias() {
        assert_eq!(
            parse_command(&["--generate-completion=fish"]).unwrap(),
            Command::PrintCompletion(ShellIntegration::Fish)
        );
        assert_eq!(
            parse_command(&["--completion", "powershell"]).unwrap(),
            Command::PrintCompletion(ShellIntegration::PowerShell)
        );
    }

    #[test]
    fn bundled_completions_cover_every_shell_and_core_option() {
        for script in [
            include_str!("../scripts/completions/anvil.bash"),
            include_str!("../scripts/completions/_anvil"),
            include_str!("../scripts/completions/anvil.fish"),
            include_str!("../scripts/completions/anvil.ps1"),
        ] {
            assert!(script.contains("anvil"));
            assert!(script.contains("generate-completion"));
            assert!(script.contains("--terminal") || script.contains("-l terminal"));
            assert!(script.contains("shell-integration"));
            assert!(script.contains("working-directory"));
            assert!(script.contains("safe-mode"));
        }
    }

    #[test]
    fn equals_values_preserve_repeated_option_prefixes_in_paths() {
        let parsed = parse_strs(&["--config=--config=custom.toml"]).unwrap();
        assert_eq!(
            parsed.config_path,
            Some(PathBuf::from("--config=custom.toml"))
        );

        assert_eq!(
            parse_command(&["--check-config=--check-config=custom.toml"]).unwrap(),
            Command::CheckConfig(
                Some(PathBuf::from("--check-config=custom.toml")),
                ReportFormat::Human
            )
        );
        let Command::Run(launch) =
            parse_command(&["--working-directory=--working-directory=project"]).unwrap()
        else {
            panic!("expected run")
        };
        assert_eq!(
            launch.working_directory,
            Some(PathBuf::from("--working-directory=project"))
        );
    }

    #[test]
    fn equals_values_do_not_accept_repeated_mode_or_shell_prefixes() {
        for arg in [
            "--mode=--mode=block",
            "--shell-integration=--shell-integration=bash",
            "--generate-completion=--generate-completion=fish",
            "--completion=--completion=zsh",
        ] {
            assert!(parse_strs(&[arg]).is_err(), "unexpectedly accepted {arg}");
        }
    }

    #[test]
    fn rejects_unknown_option() {
        assert!(parse_strs(&["--wat"])
            .unwrap_err()
            .contains("unknown option"));
    }

    #[test]
    fn execute_requires_command() {
        assert!(parse_strs(&["-e"])
            .unwrap_err()
            .contains("requires a command"));
    }

    #[test]
    fn execute_remainder_may_contain_help_or_version_flags() {
        let Command::Run(help) = parse_command(&["-e", "cargo", "--help"]).unwrap() else {
            panic!("expected run")
        };
        assert_eq!(help.execute, Some(vec!["cargo".into(), "--help".into()]));

        let Command::Run(version) = parse_command(&["--execute", "bash", "--version"]).unwrap()
        else {
            panic!("expected run")
        };
        assert_eq!(
            version.execute,
            Some(vec!["bash".into(), "--version".into()])
        );
    }

    #[test]
    fn doctor_supports_human_and_json_formats() {
        assert_eq!(
            parse_command(&["--doctor"]).unwrap(),
            Command::Doctor(ReportFormat::Human)
        );
        assert_eq!(
            parse_command(&["--doctor", "--json"]).unwrap(),
            Command::Doctor(ReportFormat::Json)
        );
        assert!(parse_strs(&["--doctor", "--verbose"]).is_err());
    }

    #[test]
    fn safe_mode_implies_a_fresh_workspace() {
        let Command::Run(options) = parse_command(&["--safe-mode"]).unwrap() else {
            panic!("expected run")
        };
        assert!(options.safe_mode);
        assert!(options.no_restore);
        assert!(options.execute.is_none());
        assert!(options.mode.is_none());
    }

    #[test]
    fn safe_mode_rejects_backend_and_execute_overrides() {
        assert!(parse_strs(&["--safe-mode", "--mode", "block"])
            .unwrap_err()
            .contains("--mode"));
        assert!(parse_strs(&["--safe-mode", "--execute", "bash"])
            .unwrap_err()
            .contains("--execute"));
    }

    #[test]
    fn config_check_supports_human_and_json_formats() {
        assert_eq!(
            parse_command(&["--check-config"]).unwrap(),
            Command::CheckConfig(None, ReportFormat::Human)
        );
        assert_eq!(
            parse_command(&["--check-config", "--json"]).unwrap(),
            Command::CheckConfig(None, ReportFormat::Json)
        );
        assert!(parse_strs(&["--check-config", "--verbose"]).is_err());
    }

    #[test]
    fn check_config_accepts_explicit_path_without_setting_global_override() {
        for args in [
            ["--check-config", "/tmp/检查.toml", "--json"],
            ["--json", "--check-config", "/tmp/检查.toml"],
            ["--check-config", "--json", "/tmp/检查.toml"],
        ] {
            let parsed = parse_strs(&args).unwrap();
            assert_eq!(parsed.config_path, None);
            assert_eq!(
                parsed.command,
                Command::CheckConfig(Some(PathBuf::from("/tmp/检查.toml")), ReportFormat::Json)
            );
        }
        assert_eq!(
            parse_command(&["--check-config=/tmp/explicit.toml"]).unwrap(),
            Command::CheckConfig(
                Some(PathBuf::from("/tmp/explicit.toml")),
                ReportFormat::Human
            )
        );
    }

    #[test]
    fn global_config_combines_with_launch_and_order_independent_utilities() {
        let launch = parse_strs(&["-c", "/tmp/custom.toml", "--no-restore"]).unwrap();
        assert_eq!(launch.config_path, Some(PathBuf::from("/tmp/custom.toml")));
        assert!(matches!(launch.command, Command::Run(_)));

        for args in [
            vec!["--config", "/tmp/custom.toml", "--doctor", "--json"],
            vec!["--doctor", "--json", "-c", "/tmp/custom.toml"],
            vec!["--check-config", "--json", "-c", "/tmp/custom.toml"],
            vec!["--config-path", "--config=/tmp/custom.toml"],
            vec!["--init-config", "-c", "/tmp/custom.toml"],
            vec!["-c", "/tmp/custom.toml", "--restore-config-backup"],
            vec!["--print-default-config", "--config", "/tmp/custom.toml"],
        ] {
            let parsed = parse_strs(&args).unwrap();
            assert_eq!(
                parsed.config_path,
                Some(PathBuf::from("/tmp/custom.toml")),
                "args: {args:?}"
            );
            assert!(!matches!(parsed.command, Command::Run(_)));
        }
    }

    #[test]
    fn config_recovery_utilities_require_exact_arguments() {
        assert_eq!(
            parse_command(&["--restore-config-backup"]).unwrap(),
            Command::RestoreConfigBackup
        );
        assert_eq!(
            parse_command(&["--config-path"]).unwrap(),
            Command::ConfigPath
        );
        assert_eq!(
            parse_command(&["--print-config-path"]).unwrap(),
            Command::ConfigPath
        );
        assert_eq!(
            parse_command(&["--print-default-config"]).unwrap(),
            Command::PrintDefaultConfig
        );
        assert!(parse_strs(&["--restore-config-backup", "extra"]).is_err());
        assert!(parse_strs(&["--config-path", "extra"]).is_err());
    }
}
