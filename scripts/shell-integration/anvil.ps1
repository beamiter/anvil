# anvil shell integration for PowerShell (Windows PowerShell 5+ / pwsh 7+).
#
# Emits FTCS / OSC 133 marks so anvil can attribute output to discrete blocks
# and know each command's exit code, plus OSC 7 so it tracks the working dir.
#
# Source from your $PROFILE, e.g.
#     if ($env:TERM_PROGRAM -in 'anvil', 'anvil-kitty') { . /path/to/anvil.ps1 }
# or unconditionally:
#     . /path/to/anvil.ps1
#
# Safe to source under non-anvil terminals: the OSC sequences are silently
# discarded by anything that doesn't parse them.

# Copy the per-pane cwd authenticator into script scope, then immediately remove
# its environment spelling so subsequently launched child processes cannot
# inherit it. Keep this ahead of the load guard for safe re-sourcing.
if (Test-Path Env:ANVIL_CWD_TOKEN) {
    $script:__anvil_cwd_token = $env:ANVIL_CWD_TOKEN
    Remove-Item Env:ANVIL_CWD_TOKEN -ErrorAction SilentlyContinue
}

# PowerShell is not an authenticated Agent-execution shell. Reserve and clear
# the private-channel names so they cannot leak into user commands.
Remove-Item Env:ANVIL_SHELL_INTEGRATION_FD -ErrorAction SilentlyContinue
Remove-Item Env:ANVIL_SHELL_INTEGRATION_TOKEN -ErrorAction SilentlyContinue

# Guard against double-sourcing in the same shell session.
if ($script:__anvil_loaded) { return }
$script:__anvil_loaded = $true

$script:__anvil_in_cmd = $false
$script:__anvil_orig_prompt = ${function:prompt}
$script:__anvil_marker_nonce = [Guid]::NewGuid().ToString('N')
$script:__anvil_marker_seq = [uint64]0
$script:__anvil_marker_id = ''

# Build an OSC payload terminated with BEL. ESC = char 27, BEL = char 7.
function __anvil_osc($payload) {
    "$([char]27)]${payload}$([char]7)"
}

function __anvil_report_cwd_seq {
    # OSC 7 — percent-encode the path so non-ASCII / spaces survive.
    $path = (Get-Location).ProviderPath
    $hostName = if ($script:__anvil_cwd_token) {
        "anvil-$($script:__anvil_cwd_token)"
    } elseif ($env:COMPUTERNAME) {
        $env:COMPUTERNAME
    } else {
        [System.Net.Dns]::GetHostName()
    }
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($path)
    $sb = [System.Text.StringBuilder]::new()
    foreach ($b in $bytes) {
        $c = [char]$b
        if (($b -ge 0x41 -and $b -le 0x5a) -or  # A-Z
            ($b -ge 0x61 -and $b -le 0x7a) -or  # a-z
            ($b -ge 0x30 -and $b -le 0x39) -or  # 0-9
            $c -eq '/' -or $c -eq '.' -or $c -eq '_' -or $c -eq '-' -or $c -eq '~') {
            [void]$sb.Append($c)
        } else {
            [void]$sb.AppendFormat('%{0:X2}', $b)
        }
    }
    __anvil_osc "7;file://${hostName}$($sb.ToString())"
}

# Replace the global `prompt` function. Build a single string composed of:
#   [OSC 133;D;<exit> if a command just finished]
#   [OSC 7;file://...]
#   [OSC 133;A]
#   <original prompt text>
#   [OSC 133;B]
#
# Returning a single string keeps PSReadLine's column accounting correct (it
# treats OSC bytes as zero-width when they're contained in the prompt return).
function global:prompt {
    # Snapshot exit info immediately — every cmdlet below clobbers $? / $LASTEXITCODE.
    $dollarQ = $?
    $lastEC = $LASTEXITCODE
    $ec = if ($dollarQ) { 0 } elseif ($lastEC) { $lastEC } else { 1 }

    $pre = ''
    if ($script:__anvil_in_cmd) {
        $pre += __anvil_osc "133;D;$ec;id=$($script:__anvil_marker_id)"
        $script:__anvil_in_cmd = $false
        $script:__anvil_marker_id = ''
    }
    $pre += __anvil_report_cwd_seq
    $pre += __anvil_osc "133;A"

    # Title: keep iTerm2-style "user@host:cwd" so anvil's tab label reflects pwd.
    $title = "$($env:USERNAME)@$([System.Net.Dns]::GetHostName()):$(Get-Location)"
    $pre += "$([char]27)]2;${title}$([char]7)"

    $orig = ''
    try {
        $orig = & $script:__anvil_orig_prompt
    } catch {
        $orig = "PS $(Get-Location)> "
    }

    $post = __anvil_osc "133;B"

    # Restore exit state so the user-visible $? / $LASTEXITCODE aren't perturbed
    # by anything this function ran. PSReadLine's renderer reads these after
    # prompt() returns when expanding `$?` in user PS1.
    $global:LASTEXITCODE = $lastEC
    if (-not $dollarQ) {
        # No clean PS way to set $? = $false; the side effect of a failing
        # expression at the end of a function call does it.
        & { Write-Error -ErrorAction SilentlyContinue 'preserve-dollar-q' } 2>$null
    }

    return "${pre}${orig}${post}"
}

# OSC 133;C — emit when the user submits a command. PSReadLine's Enter handler
# is the right hook; emit ;C just before AcceptLine actually runs the buffer.
# Skip when the buffer is empty (blank Enter at prompt produces no command).
if (Get-Module -ListAvailable PSReadLine) {
    Set-PSReadLineKeyHandler -Chord Enter -ScriptBlock {
        param($key, $arg)
        $line = $null
        $cursor = $null
        [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
        if ($line -and $line.Trim().Length -gt 0) {
            $script:__anvil_marker_seq++
            $script:__anvil_marker_id = "$($script:__anvil_marker_nonce)-$($script:__anvil_marker_seq)"
            [Console]::Write($(__anvil_osc "133;C;id=$($script:__anvil_marker_id)"))
            $script:__anvil_in_cmd = $true
        }
        [Microsoft.PowerShell.PSConsoleReadLine]::AcceptLine($key, $arg)
    }

    # Same handling for keypad Enter, which is a distinct chord.
    Set-PSReadLineKeyHandler -Chord NumPadEnter -ScriptBlock {
        param($key, $arg)
        $line = $null
        $cursor = $null
        [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
        if ($line -and $line.Trim().Length -gt 0) {
            $script:__anvil_marker_seq++
            $script:__anvil_marker_id = "$($script:__anvil_marker_nonce)-$($script:__anvil_marker_seq)"
            [Console]::Write($(__anvil_osc "133;C;id=$($script:__anvil_marker_id)"))
            $script:__anvil_in_cmd = $true
        }
        [Microsoft.PowerShell.PSConsoleReadLine]::AcceptLine($key, $arg)
    }
}

if ($env:TERM_PROGRAM -ne 'anvil-kitty') { $env:TERM_PROGRAM = 'anvil' }
