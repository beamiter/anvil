//! Antigravity CLI launch modes, mirrored across the five frontends while
//! they use a pinned terminal core. See <https://antigravity.google/docs/cli/reference/>.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Inline,
    AgentView,
}

// agy 1.6 accepts -name and --name for both long and short flags.
fn flag(arg: &str) -> Option<(&str, Option<&str>)> {
    let body = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'))?;
    Some(
        body.split_once('=')
            .map_or((body, None), |(k, v)| (k, Some(v))),
    )
}

// Match the CLI's Go boolean flags. In particular, "--continue false"
// has a positional argument, while "--continue=false" is a single flag.
fn boolean(value: Option<&str>) -> Option<bool> {
    match value {
        None | Some("1" | "t" | "T" | "true" | "True" | "TRUE") => Some(true),
        Some("0" | "f" | "F" | "false" | "False" | "FALSE") => Some(false),
        _ => None,
    }
}

fn agent_view<'a>(args: impl Iterator<Item = &'a str>) -> Option<Mode> {
    // Agent View accepts a multi-word search and has its own flag set.
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg.starts_with('-') {
            let (key, value) = flag(arg)?;
            if !matches!(key, "needs-you" | "remote-agent") {
                return None;
            }
            boolean(value)?;
        }
    }
    Some(Mode::AgentView)
}

/// An allowlist keeps new batch flags and subcommands out of the transcript
/// reader. Consume option values before interpreting subcommand names.
pub(crate) fn mode<'a>(mut args: impl Iterator<Item = &'a str>) -> Option<Mode> {
    let mut server = false;
    let mut no_server = false;
    while let Some(arg) = args.next() {
        if arg == "agentview" || arg == "--" {
            if server && no_server {
                return None;
            }
            if arg == "--" {
                match args.next() {
                    None => return Some(Mode::Inline),
                    Some("agentview") => {}
                    _ => return None,
                }
            }
            return agent_view(args);
        }
        let (key, attached) = flag(arg)?;
        match key {
            "mode" | "model" | "effort" | "agent" | "add-dir" | "settings" | "project"
            | "log-file" | "r" | "conversation" | "resume" | "i" | "prompt-interactive" => {
                let value = attached.or_else(|| args.next().filter(|v| !v.starts_with('-')))?;
                if value.is_empty() {
                    return None;
                }
            }
            "server" => server = boolean(attached)?,
            "no-server" => no_server = boolean(attached)?,
            "c"
            | "continue"
            | "sandbox"
            | "remote-control"
            | "remote-agent"
            | "new-project"
            | "dangerously-skip-permissions" => {
                boolean(attached)?;
            }
            _ => return None,
        }
    }
    (!(server && no_server)).then_some(Mode::Inline)
}

#[cfg(test)]
mod tests {
    use super::{mode, Mode};

    #[test]
    fn interactive_prompts_and_option_values_keep_their_boundaries() {
        for args in [
            vec![],
            vec!["-c"],
            vec!["--conversation=abc"],
            vec!["--resume", "abc"],
            vec!["--resume=abc"],
            vec!["--server", "-r", "abc"],
            vec!["--model", "models", "--agent", "usage", "--mode=plan"],
            vec!["--project", "test space", "--effort", "high", "--continue"],
            vec!["--add-dir", "my dir", "-i", "检查 -p 和 --hub"],
            vec!["--prompt-interactive=--print"],
        ] {
            assert_eq!(mode(args.iter().copied()), Some(Mode::Inline), "{args:?}");
        }
        assert_eq!(
            mode(["--no-server", "agentview", "--needs-you", "my query"].into_iter()),
            Some(Mode::AgentView)
        );
    }

    #[test]
    fn native_resume_aliases_and_agent_view_flags_have_distinct_owners() {
        for args in [
            vec!["-continue"],
            vec!["--c"],
            vec!["--continue=1"],
            vec!["--continue=FALSE"],
            vec!["-resume=abc"],
            vec!["--r", "abc"],
            vec!["-no-server", "-conversation=abc"],
            vec!["--i=agentview"],
            vec!["--server=false", "--no-server"],
        ] {
            assert_eq!(mode(args.iter().copied()), Some(Mode::Inline), "{args:?}");
        }
        for args in [
            vec!["agentview", "--needs-you=true"],
            vec!["agentview", "first", "second", "-needs-you"],
            vec!["agentview", "--remote-agent", "--needs-you=0", "my query"],
            vec!["--no-server", "--", "agentview"],
            vec!["agentview", "--", "--needs-you"],
        ] {
            assert_eq!(
                mode(args.iter().copied()),
                Some(Mode::AgentView),
                "{args:?}"
            );
        }
        for args in [
            vec!["--continue", "false"],
            vec!["--continue=on"],
            vec!["---continue"],
            vec!["-continue", "-print=task"],
            vec!["-resume=abc", "--p", "task"],
            vec!["--resume=abc", "-hub"],
            vec!["--server", "--no-server"],
            vec!["--needs-you", "agentview"],
            vec!["agentview", "--continue"],
            vec!["agentview", "search", "--project=dir"],
            vec!["agentview", "--needs-you=on"],
            vec!["--", "models"],
        ] {
            assert_eq!(mode(args.iter().copied()), None, "{args:?}");
        }
    }

    #[test]
    fn print_services_management_and_incomplete_options_stay_native() {
        for args in [
            vec!["-p", "task"],
            vec!["--continue", "--print=task"],
            vec!["--resume", "abc", "--print=task"],
            vec!["--resume=abc", "-p", "task"],
            vec!["--resume=abc", "--hub"],
            vec!["-c", "-ptask"],
            vec!["--prompt", "task"],
            vec!["--prompt=task"],
            vec!["--output-format", "json"],
            vec!["--hub"],
            vec!["--no-server", "server", "start"],
            vec!["--model", "test", "models"],
            vec!["usage"],
            vec!["acp"],
            vec!["conversations", "list"],
            vec!["agentview", "--help"],
            vec!["--conversation"],
            vec!["--resume"],
            vec!["--resume="],
            vec!["--resume", "--print"],
            vec!["--agent="],
            vec!["-i", "-p"],
            vec!["--version"],
            vec!["--unknown"],
        ] {
            assert_eq!(mode(args.iter().copied()), None, "{args:?}");
        }
    }
}
