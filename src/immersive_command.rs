//! Conservative command-line classification for the space-saving Blocks bar.
//! No subprocesses or shell evaluation. Keep paging and the reader in sync.

#[path = "agy_cli.rs"]
mod agy_cli;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Immersive,
    Codex,
    Claude,
    Antigravity,
}

pub(crate) fn immersive_block_command(command: &str) -> bool {
    classify_command(command).is_some()
}

pub(crate) fn reading_agent_command(command: &str) -> bool {
    matches!(
        classify_command(command),
        Some(Surface::Codex | Surface::Claude | Surface::Antigravity)
    )
}

pub(crate) fn reading_agent_argv(argv: &[String]) -> bool {
    matches!(
        classify(argv),
        Some(Surface::Codex | Surface::Claude | Surface::Antigravity)
    )
}

pub(crate) fn agy_argv(argv: &[String]) -> bool {
    classify(argv) == Some(Surface::Antigravity)
}

fn classify_command(command: &str) -> Option<Surface> {
    classify(&shell_words(command)?)
}

const MAX_COMMAND_BYTES: usize = 16 * 1024;

fn classify(words: &[String]) -> Option<Surface> {
    // Direct launches already carry exact argument boundaries. Keep the same
    // bound as shell input without quoting and re-parsing user prompts.
    let mut remaining = MAX_COMMAND_BYTES;
    for word in words {
        remaining = remaining.checked_sub(word.len().max(1))?;
    }
    let mut args = words.iter().map(String::as_str).peekable();
    let mut package_launcher = false;
    let mut npm_separator = false;
    let name = loop {
        let word = args.next()?;
        if assignment(word) {
            continue;
        }
        let name = match word {
            "@anthropic-ai/claude-code" => "claude",
            "@google/gemini-cli" => "gemini",
            value if package_launcher && codex_npm_package(value) => "codex",
            value if value.starts_with('@') => return None,
            _ => match word.rsplit('/').next().unwrap_or(word) {
                "codex.js" => "codex",
                basename => basename,
            },
        };
        match name {
            "command" | "exec" => {
                if args.peek() == Some(&"--") {
                    args.next();
                }
            }
            "env" => {
                while let Some(&arg) = args.peek() {
                    match arg {
                        "--" => {
                            args.next();
                            break;
                        }
                        "-i" | "--ignore-environment" => {
                            args.next();
                        }
                        "-u" | "--unset" => {
                            args.next();
                            args.next();
                        }
                        _ if assignment(arg) => {
                            args.next();
                        }
                        _ => break,
                    }
                }
            }
            "sudo" => {
                while let Some(&arg) = args.peek() {
                    match arg {
                        "--" => {
                            args.next();
                            break;
                        }
                        "-u" | "-g" => {
                            args.next();
                            args.next();
                        }
                        "-E" | "-H" | "-n" => {
                            args.next();
                        }
                        _ => break,
                    }
                }
            }
            "node" | "nodejs" => {
                // Match the npm wrapper only in script position, never an
                // unrelated Node program with "codex" in its arguments.
                if args.next()?.rsplit('/').next() != Some("codex.js") {
                    return None;
                }
                break "codex";
            }
            "npx" | "bunx" | "npm" | "pnpm" | "bun" => {
                match name {
                    "npm" if !matches!(args.next()?, "exec" | "x") => return None,
                    "pnpm" if !matches!(args.next()?, "dlx" | "exec") => return None,
                    "bun" if args.next()? != "x" => return None,
                    _ => {}
                }
                package_launcher = true;
                if matches!(args.peek(), Some(&"--yes" | &"-y" | &"--no-install")) {
                    args.next();
                }
                // npm exec consumes its first -- even after the package.
                // npx forwards all arguments after the package verbatim.
                npm_separator = name == "npm" && args.peek() != Some(&"--");
                if args.peek() == Some(&"--") {
                    args.next();
                }
            }
            _ => {
                if npm_separator && args.peek() == Some(&"--") {
                    args.next();
                }
                break name;
            }
        }
    };
    if name == "agy" && !package_launcher {
        return match agy_cli::mode(args)? {
            agy_cli::Mode::Inline => Some(Surface::Antigravity),
            // Agent View runs its own multi-session navigator.
            agy_cli::Mode::AgentView => Some(Surface::Immersive),
        };
    }
    if name == "codex" {
        return codex_surface(args);
    }
    let agent = matches!(name, "claude" | "gemini" | "opencode" | "aider");
    let mut positional = false;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if matches!(arg, "-h" | "--help" | "--version") {
            return None;
        }
        if matches!(
            (name, arg),
            ("claude", "-p" | "--print")
                | ("gemini", "-p" | "--prompt")
                | ("aider", "--message" | "-m")
        ) || (name == "gemini" && arg.starts_with("--prompt="))
            || (name == "aider" && arg.starts_with("--message="))
        {
            return None;
        }
        if matches!(arg, "--model" | "-m" | "--config" | "-c") {
            args.next();
            continue;
        }
        if agent && !positional && !arg.starts_with('-') {
            positional = true;
            if matches!(
                (name, arg),
                ("claude", "auth" | "mcp" | "update" | "doctor" | "install")
                    | ("gemini", "mcp" | "extensions")
                    | ("opencode", "run" | "serve" | "auth" | "models" | "mcp")
            ) {
                return None;
            }
        }
    }
    if name == "claude" {
        return Some(Surface::Claude);
    }
    (matches!(
        name,
        "vi" | "vim"
            | "nvim"
            | "view"
            | "vimdiff"
            | "emacs"
            | "nano"
            | "hx"
            | "helix"
            | "kak"
            | "less"
            | "most"
            | "more"
            | "top"
            | "htop"
            | "btop"
            | "yazi"
            | "ranger"
            | "nnn"
            | "tmux"
            | "screen"
            | "lazygit"
            | "lazydocker"
            | "k9s"
    ) || agent)
        .then_some(Surface::Immersive)
}

// Only the root subcommand selects batch mode. A profile, session name,
// or a prompt following -- may itself be called "exec" or "review".
fn codex_surface<'a>(
    mut args: std::iter::Peekable<impl Iterator<Item = &'a str>>,
) -> Option<Surface> {
    let mut positional = false;
    let mut surface = Surface::Codex;
    while let Some(arg) = args.next() {
        match arg {
            "--" => break,
            "-h" | "--help" | "-V" | "--version" => return None,
            "-m"
            | "--model"
            | "-c"
            | "--config"
            | "-p"
            | "--profile"
            | "-C"
            | "--cd"
            | "-s"
            | "--sandbox"
            | "-a"
            | "--ask-for-approval"
            | "--enable"
            | "--disable"
            | "--remote"
            | "--remote-auth-token-env"
            | "--local-provider"
            | "--add-dir" => {
                args.next_if(|value| !value.starts_with('-') || *value == "-")?;
            }
            // -i accepts multiple paths up to the next option. An attached
            // value (--image=...) is self-contained like other long options.
            "-i" | "--image" => {
                args.next_if(|value| !value.starts_with('-'))?;
                while args.next_if(|value| !value.starts_with('-')).is_some() {}
            }
            _ if arg.starts_with('-') => {}
            _ if surface == Surface::Immersive => return None, // cloud subcommands
            _ if positional => {}
            "cloud" => surface = Surface::Immersive,
            "exec" | "e" | "review" | "login" | "logout" | "completion" | "mcp" | "mcp-server"
            | "app-server" | "apply" | "a" | "plugin" | "remote-control" | "update" | "doctor"
            | "sandbox" | "debug" | "queue" | "archive" | "delete" | "migrate-rollouts"
            | "migrate-nfs-db" | "unarchive" | "exec-server" | "features" | "help" => return None,
            _ => positional = true,
        }
    }
    Some(surface)
}

fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(key, _)| {
        !key.is_empty()
            && key
                .bytes()
                .enumerate()
                .all(|(i, c)| c == b'_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
    })
}

fn codex_npm_package(word: &str) -> bool {
    word == "@openai/codex"
        || word.strip_prefix("@openai/codex@").is_some_and(|version| {
            version.len() <= 128
                && version
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && version.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+')
                })
        })
}

// Parse only simple argv, preserving quoted option values. Compound commands
// are ambiguous; alternate-screen detection remains authoritative for them.
fn shell_words(command: &str) -> Option<Vec<String>> {
    if command.len() > MAX_COMMAND_BYTES {
        return None;
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    for ch in command.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            started = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                word.push(ch);
            }
        } else {
            match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    started = true;
                }
                ';' | '|' | '&' | '<' | '>' | '`' | '\n' => return None,
                c if c.is_whitespace() => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                _ => {
                    word.push(ch);
                    started = true;
                }
            }
        }
    }
    if escaped || quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::immersive_block_command as tui;
    #[test]
    fn interactive_launchers_and_profiles() {
        for command in [
            "vim",
            "/usr/bin/vim README.md",
            "codex --no-alt-screen",
            "codex -p work",
            "codex --profile exec",
            "codex -c 'model=\"local model\"'",
            "TERM=xterm env FOO=bar codex",
            "env -u TERM codex",
            "command -- vim",
            "exec vim",
            "sudo -u root vim",
            "npx -y @openai/codex",
            "pnpm dlx @openai/codex",
            "bunx @anthropic-ai/claude-code",
            "'/opt/my apps/codex'",
            "codex 'please explain exec and -p'",
        ] {
            assert!(tui(command), "{command}");
        }
    }
    #[test]
    fn batch_and_ambiguous_commands_keep_navigation() {
        for command in [
            "",
            "echo codex",
            "cargo test",
            "codex exec --json",
            "env A=1 codex -p work exec",
            "npx -y @openai/codex exec",
            "claude -p hello",
            "gemini --prompt=hello",
            "opencode run hello",
            "aider --message hello",
            "vim --version",
            "codex --help",
            "codex completion",
            "sudo -l",
            "command -v vim",
            "echo ok; vim",
            "codex &",
            "codex 'unfinished",
        ] {
            assert!(!tui(command), "{command}");
        }
    }
}

#[cfg(test)]
mod reading_tests {
    use super::reading_agent_command as reads;
    #[test]
    fn agy_reads_only_interactive_conversations_in_shell_and_direct_launches() {
        for (command, immersive, reads) in [
            ("agy", true, true),
            ("env LANG=C '/opt/my tools/agy' -c", true, true),
            ("command agy --conversation abc", true, true),
            ("agy -resume=abc", true, true),
            ("agy --continue --print='task'", false, false),
            ("agy agentview --needs-you=true my query", true, false),
            ("agy -i '检查 --print | less'", true, true),
            ("agy --no-server agentview --needs-you", true, false),
            ("agy --hub", false, false),
            ("agy --prompt=task", false, false),
            ("agy --continue -p hello", false, false),
            ("agy models", false, false),
            ("echo agy", false, false),
            ("npx agy", false, false),
            ("ssh host agy", false, false),
        ] {
            let argv = super::shell_words(command).unwrap();
            assert_eq!(
                super::immersive_block_command(command),
                immersive,
                "{command}"
            );
            assert_eq!(super::reading_agent_command(command), reads, "{command}");
            assert_eq!(super::reading_agent_argv(&argv), reads, "{command}");
            assert_eq!(super::agy_argv(&argv), reads, "{command}");
        }
        assert!(!reads("agy | less"));
        assert!(!reads("agy -i 'unfinished"));
        assert!(!reads(&format!(
            "agy -i {}",
            "x".repeat(super::MAX_COMMAND_BYTES)
        )));
    }

    #[test]
    fn only_interactive_agent_executables_own_session_paging() {
        for command in [
            "codex --no-alt-screen",
            "claude",
            "env FOO=bar npx -y @anthropic-ai/claude-code",
            "command /opt/bin/codex resume abc",
        ] {
            assert!(reads(command), "{command}");
        }
        for command in [
            "echo codex",
            "vim codex",
            "less claude",
            "codex exec task",
            "claude --print test",
            "claude --help",
            "ssh host codex",
        ] {
            assert!(!reads(command), "{command}");
        }
    }

    #[test]
    fn codex_options_and_launchers_preserve_prompt_boundaries() {
        for command in [
            "codex resume review",
            "codex -m exec fork --last",
            "codex --profile login --add-dir 'my dir' agents",
            "codex --image snapshot.png review",
            "codex -- exec",
            "codex -- --version",
            "npx -y @openai/codex@latest -- exec",
            "npm exec -- codex -- exec",
            "npm x --yes @openai/codex@0.172.0 -- resume --last",
            "pnpm dlx @openai/codex@latest fork --last",
            "bun x @openai/codex",
            "env A=1 node '/my tools/codex.js' resume --last",
        ] {
            assert!(reads(command), "{command}");
            assert!(super::immersive_block_command(command), "{command}");
            assert!(super::reading_agent_argv(
                &super::shell_words(command).unwrap()
            ));
        }
    }

    #[test]
    fn utilities_and_services_do_not_take_over_paging() {
        for command in [
            "codex -V",
            "codex -m --help",
            "codex -p",
            "codex help resume",
            "codex --enable example doctor",
            "codex --remote ws://localhost:1234 exec --json",
            "codex --add-dir 'my dir' queue --thread x --message hello",
            "codex --local-provider ollama features list",
            "codex --image=a.png e task",
            "codex -i a.png b.png --search review",
            "codex --model=exec a",
            "codex cloud list",
            "codex archive test",
            "codex exec-server",
            "codex resume --help",
            "npm exec codex -- exec task",
            "npm exec -- @openai/codex@latest app-server",
            "npx @other/codex",
            "node script.js codex.js",
            "node codex.js plugin list",
        ] {
            assert!(!reads(command), "{command}");
            assert!(!super::immersive_block_command(command), "{command}");
            assert!(!super::reading_agent_argv(
                &super::shell_words(command).unwrap()
            ));
        }
        assert!(super::immersive_block_command("codex cloud"));
        assert!(!reads("codex cloud"));
    }
}
