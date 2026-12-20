//! Child-local settings for reading interactive CLI conversations.
//! Kept identical in the four frontends until the next shared-core release.

use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const CODEX: jterm_core::vendored_script::VendoredScript =
    jterm_core::vendored_script::VendoredScript {
        name: "codex",
        source: r#"#!/bin/sh
# Remove this shim alone, preserving all other PATH entries and their order.
shim_dir=${0%/*}
rest=${PATH-}
clean=
separator=
while :; do
    entry=${rest%%:*}
    if [ "$entry" != "$shim_dir" ]; then
        clean=$clean$separator$entry
        separator=:
    fi
    case $rest in *:*) rest=${rest#*:} ;; *) break ;; esac
done
PATH=$clean
export PATH
program=$(command -v codex) || { printf '%s\n' 'codex: executable not found' >&2; exit 127; }
if [ "${JTERM_AGENT_SCROLLBACK-}" != 1 ]; then
    exec "$program" "$@"
fi
for arg do
    # Anything after -- is positional, even a literal --no-alt-screen prompt.
    [ "$arg" != -- ] || break
    [ "$arg" != --no-alt-screen ] || exec "$program" "$@"
done
# Retain the resume ID prefix used for live-session discovery.
if [ "${1-}" = resume ] && [ "$#" -ge 2 ]; then
    case $2 in
        -*) ;;
        *) id=$2; shift 2; exec "$program" resume "$id" --no-alt-screen "$@" ;;
    esac
fi
exec "$program" --no-alt-screen "$@"
"#,
    };

fn value<'a>(block: &'a [CString], name: &str) -> Option<&'a [u8]> {
    block.iter().find_map(|entry| {
        let (key, value) = entry.as_bytes().split_at_checked(name.len())?;
        (key == name.as_bytes())
            .then(|| value.strip_prefix(b"="))
            .flatten()
    })
}

fn set(block: &mut Vec<CString>, name: &str, value: &[u8]) {
    let prefix = format!("{name}=");
    block.retain(|entry| !entry.as_bytes().starts_with(prefix.as_bytes()));
    let mut entry = prefix.into_bytes();
    entry.extend_from_slice(value);
    if let Ok(entry) = CString::new(entry) {
        block.push(entry);
    }
}

fn prepare(mut block: Vec<CString>, directory: Option<&Path>) -> Vec<CString> {
    if value(&block, "JTERM_AGENT_SCROLLBACK") == Some(b"0") {
        return block;
    }
    // Presence wins, including an explicit 0 from the user.
    if value(&block, "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN").is_none() {
        set(&mut block, "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", b"1");
    }
    let Some(directory) = directory else {
        return block;
    };
    let Some(path) = value(&block, "PATH") else {
        return block;
    };
    // Do not make an absent CLI appear installed. Also avoid nested shims.
    let paths: Vec<_> = std::env::split_paths(OsStr::from_bytes(path))
        .filter(|entry| entry != directory)
        .collect();
    let Ok(clean_path) = std::env::join_paths(&paths) else {
        return block;
    };
    if jterm_core::host::find_executable_in("codex", Some(&clean_path)).is_none() {
        return block;
    }
    if let Err(error) = CODEX.materialize(directory) {
        log::warn!("could not prepare CLI scrollback integration: {error}");
        return block;
    }
    let Ok(path) = std::env::join_paths(std::iter::once(directory.to_path_buf()).chain(paths))
    else {
        return block;
    };
    set(&mut block, "PATH", path.as_bytes());
    block
}

/// Main-screen agent sessions expose local transcript navigation. An explicit
/// integration opt-out preserves the CLI's own keyboard/scroll ownership.
pub(crate) fn is_inline_session(command: &str) -> bool {
    std::env::var_os("JTERM_AGENT_SCROLLBACK").as_deref() != Some(OsStr::new("0"))
        && crate::immersive_command::reading_agent_command(command)
}

pub(crate) fn is_inline_launch(argv: &[String]) -> bool {
    std::env::var_os("JTERM_AGENT_SCROLLBACK").as_deref() != Some(OsStr::new("0"))
        && crate::immersive_command::reading_agent_argv(argv)
}

/// Keep direct launches aligned with the shell shim's scrollback opt-in.
/// Codex otherwise decides whether to use the alternate screen for its sidebar.
pub(crate) fn inline_argv(argv: &[String]) -> Vec<String> {
    inline_argv_with_setting(argv, std::env::var_os("JTERM_AGENT_SCROLLBACK").as_deref())
}

fn inline_argv_with_setting(argv: &[String], setting: Option<&OsStr>) -> Vec<String> {
    let mut argv = argv.to_vec();
    if setting == Some(OsStr::new("1"))
        && argv
            .first()
            .and_then(|program| Path::new(program).file_name())
            .is_some_and(|name| name == "codex" || name == "codex.js")
        && !argv
            .iter()
            .skip(1)
            .take_while(|arg| arg.as_str() != "--")
            .any(|arg| arg == "--no-alt-screen")
    {
        // agent_sessions identifies active sessions by the resume ID prefix.
        let resume = argv.get(1).is_some_and(|op| op == "resume")
            && argv.get(2).is_some_and(|id| !id.starts_with('-'));
        argv.insert(if resume { 3 } else { 1 }, "--no-alt-screen".into());
    }
    argv
}

/// Run in the parent before fork. Never mutate the terminal process environment.
pub(crate) fn environment(block: Vec<CString>) -> Vec<CString> {
    let directory = dirs::cache_dir().map(|root| root.join("jterm/agent-cli/bin"));
    prepare(block, directory.as_deref())
}

pub(crate) fn vte_environment(block: Vec<String>) -> Vec<String> {
    environment(
        block
            .into_iter()
            .filter_map(|entry| CString::new(entry).ok())
            .collect(),
    )
    .into_iter()
    .filter_map(|entry| entry.into_string().ok())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_direct_argv_selects_only_interactive_agent_launches() {
        let args = |values: &[&str]| {
            values
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect::<Vec<_>>()
        };
        for values in [
            vec!["/opt/my tools/codex", "resume", "session-id"],
            vec!["env", "CODEX_HOME=/tmp/my home", "codex", "resume", "last"],
            vec!["claude", "--resume", "session-id"],
        ] {
            assert!(is_inline_launch(&args(&values)), "{values:?}");
        }
        for values in [
            vec!["bash", "-c", "codex"],
            vec!["vim"],
            vec!["echo", "codex"],
            vec!["codex", "exec", "prompt"],
            vec!["claude", "--print", "prompt"],
        ] {
            assert!(!is_inline_launch(&args(&values)), "{values:?}");
        }
    }

    #[test]
    fn defaults_preserve_explicit_choices_and_other_environment() {
        let block = prepare(vec![CString::new("X=unchanged").unwrap()], None);
        assert_eq!(
            value(&block, "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN"),
            Some(b"1".as_slice())
        );
        assert_eq!(value(&block, "X"), Some(b"unchanged".as_slice()));
        let original = vec![CString::new("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=0").unwrap()];
        assert_eq!(prepare(original.clone(), None), original);
        let original = vec![CString::new("JTERM_AGENT_SCROLLBACK=0").unwrap()];
        assert_eq!(prepare(original.clone(), None), original);
    }

    #[test]
    fn direct_argv_preserves_literal_flag_after_option_terminator() {
        for program in ["codex", "/opt/my tools/codex.js"] {
            let args = [program, "--", "--no-alt-screen"].map(String::from);
            let expected = [program, "--no-alt-screen", "--", "--no-alt-screen"].map(String::from);
            let enabled = Some(OsStr::new("1"));
            assert_eq!(inline_argv_with_setting(&args, enabled), expected);
            assert_eq!(inline_argv_with_setting(&expected, enabled), expected);
            for setting in [None, Some(OsStr::new("0"))] {
                assert_eq!(inline_argv_with_setting(&args, setting), args);
            }
        }
    }

    #[test]
    fn codex_new_resume_and_exec_keep_exact_arguments_and_exit_status() {
        let root = std::env::temp_dir().join(format!("agent-cli-{}", uuid::Uuid::new_v4()));
        let bin = root.join("real bin");
        let shim = root.join("shim bin");
        std::fs::create_dir_all(&bin).unwrap();
        jterm_core::vendored_script::VendoredScript {
            name: "codex",
            source: "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 23\n",
        }
        .materialize(&bin)
        .unwrap();
        let block = prepare(
            vec![CString::new(format!("PATH={}", bin.display())).unwrap()],
            Some(&shim),
        );
        assert_eq!(prepare(block.clone(), Some(&shim)), block);
        for (args, flag_at) in [
            (vec!["中文 prompt; $(false)"], Some(0)),
            (vec!["resume", "session-id"], Some(2)),
            (
                vec!["resume", "name with spaces", "--", "--no-alt-screen"],
                Some(2),
            ),
            (vec!["resume", "--last"], Some(0)),
            (vec!["exec", "a b"], Some(0)),
            (vec!["--no-alt-screen", "resume", "session-id"], None),
            (vec!["resume", "session-id", "--no-alt-screen"], None),
            (vec!["--", "--no-alt-screen"], Some(0)),
            (vec!["--no-alt-screen", "--", "--no-alt-screen"], None),
        ] {
            for setting in [None, Some("0"), Some("1")] {
                let mut command = std::process::Command::new(shim.join("codex"));
                command
                    .args(&args)
                    .env("PATH", OsStr::from_bytes(value(&block, "PATH").unwrap()))
                    .env_remove("JTERM_AGENT_SCROLLBACK");
                if let Some(setting) = setting {
                    command.env("JTERM_AGENT_SCROLLBACK", setting);
                }
                let output = command.output().unwrap();
                let mut expected = args.clone();
                if let (Some("1"), Some(index)) = (setting, flag_at) {
                    expected.insert(index, "--no-alt-screen");
                }
                assert_eq!(output.status.code(), Some(23));
                assert_eq!(
                    output.stdout,
                    format!("{}\n", expected.join("\n")).as_bytes()
                );
                let direct: Vec<_> = std::iter::once("codex")
                    .chain(args.iter().copied())
                    .map(String::from)
                    .collect();
                assert_eq!(
                    &inline_argv_with_setting(&direct, setting.map(OsStr::new))[1..],
                    expected
                );
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
