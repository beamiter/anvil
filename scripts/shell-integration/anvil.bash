# anvil shell integration for bash.
#
# Emits FTCS / OSC 133 marks so anvil can attribute output to discrete blocks
# and know each command's exit code, plus OSC 7 so it tracks the working dir.
#
# Source from ~/.bashrc, e.g.
#     [[ $TERM_PROGRAM == anvil || $TERM_PROGRAM == anvil-kitty ]] && source /path/to/anvil.bash
# or unconditionally:
#     source /path/to/anvil.bash
#
# Safe to source under non-anvil terminals: the OSC sequences are silently
# discarded by anything that doesn't parse them.

# Keep anvil's per-pane cwd authenticator in a private, non-exported shell
# variable. Remove the public environment variable before any prompt command
# (or child process) can inherit it. This intentionally precedes the load guard
# so re-sourcing cannot leave a newly supplied token exported.
if [[ ${ANVIL_CWD_TOKEN+x} ]]; then
    __anvil_cwd_token=$ANVIL_CWD_TOKEN
    unset ANVIL_CWD_TOKEN
    export -n __anvil_cwd_token
fi

# Consume the Agent command authenticator from the inherited one-shot pipe and
# remove both public spellings before any user hook or command can inherit
# them. The token value itself was never present in the environment.
__anvil_token_fd=${ANVIL_SHELL_INTEGRATION_FD:-}
unset ANVIL_SHELL_INTEGRATION_FD ANVIL_SHELL_INTEGRATION_TOKEN
# Re-sourcing must scrub/close a newly supplied public descriptor without
# replacing the private token already driving this shell's command IDs.
if [[ -n ${__ANVIL_BASH_LOADED:-} ]]; then
    if [[ $__anvil_token_fd =~ ^[0-9]+$ ]] && (( __anvil_token_fd > 2 )); then
        eval "exec ${__anvil_token_fd}<&-"
    fi
    unset __anvil_token_fd
    return 0
fi
__ANVIL_BASH_LOADED=1
__anvil_command_token=
if [[ $__anvil_token_fd =~ ^[0-9]+$ ]] && (( __anvil_token_fd > 2 )); then
    IFS= read -r -u "$__anvil_token_fd" __anvil_command_token || __anvil_command_token=
    # The descriptor number passed the numeric/range checks above. Close it
    # before a prompt hook or user command can inherit the private channel.
    eval "exec ${__anvil_token_fd}<&-"
fi
unset __anvil_token_fd
# An inherited exported variable keeps its export attribute across assignment.
# Remove it explicitly so even a hostile parent environment cannot make the
# pipe-delivered token visible to user commands.
export -n __anvil_command_token
__anvil_integration_source=${BASH_SOURCE[0]}
# Send raw OSC payload terminated with BEL.
# Integration records belong to the controlling terminal, including when Bash
# applies a compound command's redirections before invoking DEBUG. Open only
# for this write: no persistent descriptor can leak into child commands. If
# there is no controlling terminal, omit the record rather than pollute stdout.
__anvil_osc_shell_pid=${BASHPID:-$$}
__anvil_osc() {
    [[ ${BASHPID:-$$} == "$__anvil_osc_shell_pid" && ${BASH_SUBSHELL:-0} == 0 ]] || return 0
    builtin printf '\033]%s\007' "$1" 2>/dev/null >/dev/tty || :
}

if [[ $__anvil_command_token =~ ^[[:xdigit:]]{32}$ ]]; then
    # Announced inside every A..B prompt boundary. Anvil accepts the capability
    # only when it exactly matches the token retained by the parent PTY.
    __anvil_agent_ready() { __anvil_osc "7771;${__anvil_command_token}"; }
else
    # Ordinary/non-native shells still receive correlated block markers, but a
    # predictable fallback never enables review-gated Agent execution.
    __anvil_command_token=anvil-bash-${BASHPID:-$$}
    __anvil_agent_ready() { :; }
fi
# Optional logical command metadata never changes the user's history policy.
__anvil_shell_pid=${BASHPID:-$$}
__anvil_history_next=
__anvil_history_policy() {
    [[ -o history && -z ${HISTIGNORE:-} ]] || return 1
    # These policies only omit new entries. Never accept erasedups (which can
    # renumber entries), unknown tokens, or pattern-based HISTIGNORE filtering.
    local policy=${HISTCONTROL:-} token
    while [[ -n $policy ]]; do
        token=${policy%%:*}
        case $token in ''|ignorespace|ignoredups|ignoreboth) ;; *) return 1 ;; esac
        [[ $policy == *:* ]] || break
        policy=${policy#*:}
    done
    builtin shopt -q cmdhist || return 1
    [[ ${BASHPID:-$$} == "$__anvil_shell_pid" && ${BASH_SUBSHELL:-0} == 0 ]] || return 1
    # Custom traps may change history between input acceptance and preexec.
    [[ -n ${__anvil_expected_debug:-} && ${__anvil_active_traps:-} == "$__anvil_expected_debug" ]]
}

__anvil_history_entry() {
    local HISTTIMEFORMAT= LC_ALL=C raw limit=${1:-16416} 2>/dev/null || return 1
    # Bound the reader and command-substitution result, including the numeric
    # prefix. Closing the pipe stops an oversized producer without draining it.
    # Bash already owns the history entry; this does not bound its own storage.
    # A sentinel preserves trailing newlines through command substitution.
    raw=$(builtin history 1 | (
        IFS= builtin read -r -N "$limit" raw || :
        builtin printf '%s.' "$raw"
    ))
    raw=${raw%.}
    [[ $limit == 32 ]] || (( ${#raw} < 16416 )) || return 1
    raw=${raw%$'\n'}
    __anvil_history_number=
    __anvil_history_text=
    [[ -n $raw ]] || return 0
    raw=${raw#"${raw%%[![:blank:]]*}"}
    [[ $raw == *'  '* ]] || return 1
    __anvil_history_number=${raw%%'  '*}
    case $__anvil_history_number in ''|*[!0-9]*) return 1 ;; esac
    [[ $limit == 32 ]] && return 0
    __anvil_history_text=${raw#*'  '}
}

__anvil_history_arm() {
    __anvil_history_next=
    __anvil_history_policy || return
    local __anvil_history_number __anvil_history_text
    # Only the bounded number prefix is needed to arm the next command.
    __anvil_history_entry 32 || return
    local previous=${__anvil_history_number:-0}
    case $previous in ''|*[!0-9]*) return ;; esac
    case ${HISTCMD:-} in ''|*[!0-9]*) return ;; esac
    (( ${#previous} <= 9 && ${#HISTCMD} <= 9 )) || return
    (( HISTCMD == 10#$previous + 1 )) || return
    __anvil_history_next=$HISTCMD
}

__anvil_history_command_url() {
    local expected=$__anvil_history_next
    __anvil_history_next=
    __anvil_command_url=
    [[ -n $expected ]] && __anvil_history_policy || return
    local __anvil_history_number __anvil_history_text
    __anvil_history_entry || return
    [[ $__anvil_history_number == "$expected" && ${HISTCMD:-} == "$expected" ]] || return
    local LC_ALL=C i ch out= 2>/dev/null || return 1
    (( ${#__anvil_history_text} > 0 && ${#__anvil_history_text} <= 16384 )) || return
    for ((i = 0; i < ${#__anvil_history_text}; i++)); do
        ch=${__anvil_history_text:i:1}
        case $ch in
            [A-Za-z0-9._~-]) out+=$ch ;;
            *) builtin printf -v out '%s%%%02X' "$out" "'$ch" ;;
        esac
    done
    __anvil_command_url=$out
}

__anvil_marker_seq=0
__anvil_marker_id=""
export -n __anvil_marker_seq __anvil_marker_id

# OSC 133 ;A — prompt is about to be drawn.
# OSC 133 ;B — prompt drawn, waiting for user input.
__anvil_prompt_start() { __anvil_osc "133;A"; }
__anvil_prompt_end()   { __anvil_osc "133;B"; }

# OSC 133 ;C — user submitted, command is running.
__anvil_command_start() {
    ((__anvil_marker_seq++)) || true
    __anvil_marker_id="${__anvil_command_token}-${__anvil_marker_seq}"
    local __anvil_command_url
    __anvil_history_command_url || :
    if [[ -n $__anvil_command_url ]]; then
        __anvil_osc "133;C;id=${__anvil_marker_id};cmdline_url=${__anvil_command_url}"
    else
        __anvil_osc "133;C;id=${__anvil_marker_id}"
    fi
}

# OSC 133 ;D;<exit> — command finished with the given exit code.
__anvil_command_end() {
    local ec=$1
    __anvil_osc "133;D;${ec};id=${__anvil_marker_id}"
    __anvil_marker_id=""
}

# OSC 7 — report current working directory as file:// URI.
__anvil_report_cwd() {
    local host
    if [[ -n ${__anvil_cwd_token:-} ]]; then
        host="anvil-${__anvil_cwd_token}"
    else
        host=${HOSTNAME:-localhost}
    fi
    local out="" i ch
    local LC_ALL=C
    for (( i=0; i<${#PWD}; i++ )); do
        ch=${PWD:i:1}
        case $ch in
            [A-Za-z0-9._~/-]) out+=$ch ;;
            *) printf -v out '%s%%%02X' "$out" "'$ch" ;;
        esac
    done
    __anvil_osc "7;file://${host}${out}"
}

# Track command lifecycle. We need two things:
#  1) emit OSC 133;C exactly once per submitted command, after the user hits
#     Enter and before the command actually runs.
#  2) emit OSC 133;D;<exit> after the command returns and before the next
#     prompt is rendered.
#
# Bash gives us DEBUG trap (fires before each simple command) and
# PROMPT_COMMAND (fires before each prompt). We use a flag so the DEBUG trap
# only emits ;C for the first command of a pipeline.

__anvil_in_command=0
__anvil_in_prompt_command=0

__anvil_preexec() {
    [[ -n ${COMP_LINE:-} ]] && return
    [[ ${BASH_SOURCE[1]:-} == "$__anvil_integration_source" ]] && return

    # DEBUG also fires inside PROMPT_COMMAND functions. Mark the complete
    # prompt phase so neither our hook nor a user's existing hook creates a
    # phantom command block.
    if [[ ${BASH_COMMAND} == "__anvil_prompt_command" ]]; then
        __anvil_in_prompt_command=1
        return
    fi
    (( __anvil_in_prompt_command == 1 )) && return

    if (( __anvil_in_command == 0 )); then
        __anvil_in_command=1
        __anvil_command_start
        __anvil_active_traps=
    fi
}

__anvil_precmd() {
    local ec=$1
    if (( __anvil_in_command == 1 )); then
        __anvil_command_end "${ec}"
        __anvil_in_command=0
    fi
    __anvil_report_cwd
    __anvil_prompt_start
    __anvil_agent_ready
    # Re-inject the user's PS1 with ;B appended so the prompt-end mark sits at
    # the exact spot where input begins. Use \[...\] so the OSC bytes don't
    # count toward readline's column accounting.
    if [[ -z ${__ANVIL_PS1_HOOKED:-} ]]; then
        # This marker is prompt data, rendered by Bash after the visible PS1.
        PS1+=$'\\[\033]133;B\007\\]'
        __ANVIL_PS1_HOOKED=1
    fi
}

# Preserve every existing prompt hook, including Bash 5's array form, while
# making this dispatcher the sole PROMPT_COMMAND visible to the DEBUG trap.
__anvil_saved_prompt_commands=("${PROMPT_COMMAND[@]:-}")
__anvil_prompt_command() {
    local ec=$?
    local command
    __anvil_in_prompt_command=1
    __anvil_precmd "$ec"
    for command in "${__anvil_saved_prompt_commands[@]}"; do
        [[ -n $command ]] && builtin eval -- "$command"
    done
    # Saved prompt hooks may import or clear history. Arm only after them.
    __anvil_history_arm || :
    # A replaced hook must not reuse the prompt's trap observation.
    __anvil_active_traps=
    __anvil_in_prompt_command=0
}

unset PROMPT_COMMAND
PROMPT_COMMAND=__anvil_prompt_command
[[ ${TERM_PROGRAM:-} == anvil-kitty ]] || export TERM_PROGRAM=anvil
# Capture at top-level: non-inherited DEBUG traps are hidden from trap -p
# inside ordinary functions. The metadata policy needs this exact observation.
__anvil_active_traps=
trap 'if [[ $BASH_COMMAND == __anvil_prompt_command ]] || (( __anvil_in_command == 0 && __anvil_in_prompt_command == 0 )); then __anvil_active_traps=$(builtin trap -p); fi; __anvil_preexec' DEBUG
__anvil_expected_debug=$(builtin trap -p DEBUG)
