#!/usr/bin/env python3
"""Exercise Anvil's Find entry points on one native shared transcript."""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from native import Atspi, accessible_text, application_nodes, first_named, start_accessibility, wait_for
from native_jsh import application, window_for, xdotool


def find_actions_fit(pid, width):
    for label in ('Aa', 'Previous match', 'Next match', 'Close search'):
        action = first_named(pid, label)
        if action is None:
            return False
        bounds = action.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        if bounds.x < 0 or bounds.width <= 0 or bounds.x + bounds.width > width:
            return False
    return True


def pty_grid(child):
    fd = os.open(f'/proc/{child}/fd/0', os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        return os.get_terminal_size(fd)
    finally:
        os.close(fd)


def wait_for_narrow_grid(child, wide_columns):
    # GTK can publish the final column count before the pane finishes changing
    # height. On a single CPU the PTY changed from 34×31 to 34×24 after 620 ms,
    # invalidating the fresh highlight even though the width stayed constant.
    previous = None
    changed_at = time.monotonic()

    def settled():
        nonlocal previous, changed_at
        grid = pty_grid(child)
        now = time.monotonic()
        if grid != previous:
            previous, changed_at = grid, now
        if 0 < grid.columns < wide_columns and grid.lines > 0 and now - changed_at >= 1.0:
            return grid

    return wait_for('the narrow PTY grid to settle', settled)


def run(binary, root, mode="unified", legacy_environment=False):
    fixture = root / 'shell'
    fixture.write_text(
        '#!/usr/bin/python3\n'
        'import os\n'
        'import signal\n'
        'from pathlib import Path\n'
        'root = Path(__file__).parent\n'
        "resize_log = root / 'columns'\n"
        'resize_log.touch()\n'
        'def resized(*_):\n'
        "    with resize_log.open('a') as events:\n"
        '        print(os.get_terminal_size(0).columns, file=events)\n'
        'signal.signal(signal.SIGWINCH, resized)\n'
        "if (root / 'second-leader').exists():\n"
        "    slot = next(name for name in ('split', 'split-hidden', 'split-survivor')\n"
        "                if not (root / f'{name}-leader').exists())\n"
        "elif (root / 'leader').exists():\n"
        "    slot = 'second'\n"
        'else:\n'
        "    slot = 'first'\n"
        "(root / ('leader' if slot == 'first' else f'{slot}-leader')).write_text(str(os.getpid()))\n"
        "if slot == 'split':\n"
        "    print('shared-find-probe split', flush=True)\n"
        "elif slot.startswith('split-'):\n"
        "    print(f'zoom-{slot.removeprefix(\"split-\")} probe', flush=True)\n"
        "elif slot == 'second':\n"
        "    print('shared-find-probe secondary', flush=True)\n"
        'else:\n'
        "    print('shared-find-probe archived', flush=True)\n"
        '    for row in range(90):\n'
        '        print(row)\n'
        "    print('shared-find-probe live', flush=True)\n"
        "(root / f'{slot}-input').write_text(input())\n"
        "(root / f'{slot}-next-input').write_text(input())\n"
        'input()\n'
    )
    fixture.chmod(0o700)
    config = root / 'anvil.toml'
    config.write_text(f'shell = {json.dumps(str(fixture))}\nterminal_mode = {json.dumps(mode)}\n'
                      'agent_tasks_enabled = true\n'
                      'jsh_update_check = "never"\n'
                      '[keybindings]\ntoggle_tasks_panel = "F6"\n'
                      'cycle_pane_focus_forward = "F7"\ncycle_pane_focus_backward = "F8"\n')
    config.chmod(0o600)
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(('JSH_', 'JTERM_SHARED_'))
           and key not in ('ANVIL_SHELL', 'ANVIL_HISTORY_PATH', 'BASH_ENV')}
    for key in ('HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'XDG_STATE_HOME', 'XDG_RUNTIME_DIR'):
        directory = root / key
        directory.mkdir(mode=0o700)
        env[key] = str(directory)
    env.update(GDK_BACKEND='x11', GSK_RENDERER='cairo', GTK_A11Y='atspi')
    if legacy_environment:
        env.update(JTERM_SHARED_RUNTIME='0', JTERM_SHARED_ACTIVE_TERMINAL='0', JTERM_SHARED_TRANSCRIPT='0')

    def set_clipboard(text):
        subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input=text.encode(),
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       timeout=5, check=True, env=env)

    def clipboard_text():
        return subprocess.run(['xclip', '-selection', 'clipboard', '-o'], stdout=subprocess.PIPE,
                              timeout=5, check=True, env=env).stdout.decode()

    with application(binary, config, env, root / 'anvil.log', restore=False) as process:
        pid = process.pid

        def screen_view(state=Atspi.StateType.SHOWING, marker=None):
            return next((node for node in application_nodes(pid)
                         if (node.get_description() == 'Shared active terminal' or node.get_name() == 'Shared terminal screen')
                         and node.get_state_set().contains(state)
                         and (marker is None or marker in accessible_text(node))), None)

        def screen_text():
            return accessible_text(screen_view())

        def find_entry(state=Atspi.StateType.FOCUSED):
            return next((node for node in application_nodes(pid)
                         if node.get_name() == 'Find in terminal output'
                         and node.get_state_set().contains(state)
                         and node.get_text_iface() is not None), None)

        def result(marker, count, needle='shared-find-probe'):
            screen = screen_view()
            displayed = accessible_text(screen)
            if marker not in displayed or not first_named(pid, count) or not find_entry():
                return False
            # Navigation must paint the current occurrence, even when the GTK
            # history viewport arrives after the result count changes.
            offset = displayed.index(marker)
            next_offset = offset + len(needle)
            text = screen.get_text_iface()
            match_style, start, end = Atspi.Text.get_attribute_run(text, offset + 1, False)
            neighbor_style, _, _ = Atspi.Text.get_attribute_run(text, next_offset + 1, False)
            # AT-SPI can return a missing run during a tab or viewport change.
            if match_style is None or neighbor_style is None:
                return False
            return (start, end) == (offset, next_offset) and (
                match_style.get('bg-color') != neighbor_style.get('bg-color')
            )

        wait_for('the live transcript', lambda: 'shared-find-probe live' in screen_text())
        assert 'shared-find-probe archived' not in screen_text()
        leader = int((root / 'leader').read_text())
        tty = Path(f'/proc/{leader}/fd/0').readlink()
        assert str(tty).startswith('/dev/pts/')
        if mode == 'vte':
            xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        else:
            button = wait_for('Unified Find toolbar button', lambda: first_named(pid, 'Find text in this terminal'))
            assert Atspi.Action.do_action(button.get_action_iface(), 0)
        wait_for('application Find from the toolbar', find_entry)
        clipboard_query = 'paste café 中文'
        set_clipboard(clipboard_query)
        xdotool('key', '--clearmodifiers', 'ctrl+shift+v')
        wait_for('clipboard shortcut pastes the Unicode query into Find',
                 lambda: accessible_text(find_entry()) == clipboard_query)
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        set_clipboard('clipboard sentinel')
        xdotool('key', '--clearmodifiers', 'ctrl+shift+c')
        wait_for('clipboard shortcut copies the focused Find selection',
                 lambda: clipboard_text() == clipboard_query)
        print('Anvil Find copied and pasted Unicode in the focused editor.')
        needle = 'shared-find-probe'
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', '--delay', '2', needle)
        wait_for('first hit in the live viewport', lambda: result('shared-find-probe live', '1 of 2'))
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('next hit on the mounted archived transcript', lambda: result('shared-find-probe archived', '2 of 2'))
        if mode == 'unified':
            button = wait_for('Find toolbar button on the same pane',
                              lambda: first_named(pid, 'Find text in this terminal'))
            bounds = button.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            xdotool('mousemove', '--window', window_for(pid), str(bounds.x + bounds.width // 2),
                    str(bounds.y + bounds.height // 2), 'click', '1')
            wait_for('Find remains focused after clicking its toolbar button', find_entry)
            time.sleep(.35)
            assert result('shared-find-probe archived', '2 of 2')
        xdotool('key', '--clearmodifiers', 'shift+Return')
        wait_for('previous hit in the live viewport', lambda: result('shared-find-probe live', '1 of 2'))
        xdotool('key', '--clearmodifiers', 'F3')
        wait_for('F3 reveals the archived hit', lambda: result('shared-find-probe archived', '2 of 2'))
        xdotool('key', '--clearmodifiers', 'shift+F3')
        wait_for('Shift+F3 returns to the live hit', lambda: result('shared-find-probe live', '1 of 2'))
        assert accessible_text(find_entry()) == needle
        if mode == 'unified':
            find_grid = pty_grid(leader)
            xdotool('key', '--clearmodifiers', 'F6')
            wait_for('Agent Tasks replaces the live terminal while Find is open', lambda: not screen_view())
            time.sleep(.35)
            xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
            wait_for('Find returns from Agent Tasks and paints the retained query',
                     lambda: result('shared-find-probe live', '1 of 2'))
            assert accessible_text(find_entry()) == needle
            assert Path(f'/proc/{leader}/fd/0').readlink() == tty
            # The restored hit must already use the pane with its shelf back.
            restored_grid = pty_grid(leader)
            assert restored_grid == find_grid, (restored_grid, find_grid)
            wide_columns = restored_grid.columns
            window = window_for(pid)
            xdotool('windowsize', '--sync', window, '390', '690')
            dimensions = xdotool('getwindowgeometry', '--shell', window).splitlines()
            assert 'WIDTH=390' in dimensions and 'HEIGHT=690' in dimensions, dimensions
            wait_for('all Find actions fit in a narrow window', lambda: find_actions_fit(pid, 390))
            narrow_grid = wait_for_narrow_grid(leader, wide_columns)
            assert accessible_text(find_entry()) == 'shared-find-probe'
            # Submit a fresh query after the user resize so only navigation can
            # invalidate this search frame or cause another PTY resize.
            needle = 'shared-find-prob'
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '--delay', '2', needle)
            wait_for('first highlighted live hit at 390×690',
                     lambda: result('shared-find-probe live', '1 of 2', needle))
            assert pty_grid(leader) == narrow_grid
            narrow_columns = narrow_grid.columns
            events = root / 'columns'
            checkpoint = len(events.read_text().splitlines())
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('next highlighted archived hit at 390×690',
                     lambda: result('shared-find-probe archived', '2 of 2', needle))
            assert pty_grid(leader) == narrow_grid
            xdotool('key', '--clearmodifiers', 'shift+Return')
            wait_for('previous highlighted live hit at 390×690',
                     lambda: result('shared-find-probe live', '1 of 2', needle))
            assert pty_grid(leader) == narrow_grid
            observed = events.read_text().splitlines()[checkpoint:]
            assert all(int(columns) == narrow_columns for columns in observed), (narrow_columns, observed)
            print(f'Anvil Unified Find at 390×690 kept {narrow_columns} PTY columns across Live → History → Live.')
            for _ in range(6):
                if first_named(pid, 'Next match', Atspi.StateType.FOCUSED):
                    break
                xdotool('key', '--clearmodifiers', '--delay', '80', 'Tab')
            wait_for('keyboard focus on the Next action',
                     lambda: first_named(pid, 'Next match', Atspi.StateType.FOCUSED))
        open_grid = pty_grid(leader)
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('Find bar closes', lambda: not find_entry(Atspi.StateType.SHOWING))
        wait_for('closing Find gives the terminal more rows', lambda: pty_grid(leader).lines > open_grid.lines)
        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('application Find from the workspace shortcut', find_entry)
        assert accessible_text(find_entry()) == needle
        wait_for('the PTY returns to the open Find grid', lambda: pty_grid(leader) == open_grid)
        wait_for('the reopened Find highlight survives the PTY resize',
                 lambda: result('shared-find-probe live', '1 of 2', needle))
        assert Path(f'/proc/{leader}/fd/0').readlink() == tty

        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('closed Find before opening another tab', lambda: not find_entry(Atspi.StateType.SHOWING))
        xdotool('windowsize', '--sync', window_for(pid), '900', '690')
        xdotool('key', '--clearmodifiers', 'ctrl+shift+t')
        wait_for('second tab has its own transcript', lambda: 'shared-find-probe secondary' in screen_text())
        second = int((root / 'second-leader').read_text())
        assert Path(f'/proc/{second}/fd/0').readlink() != tty
        xdotool('key', '--clearmodifiers', 'ctrl+shift+Tab')
        wait_for('first tab selected again', lambda: 'shared-find-probe live' in screen_text())
        xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
        wait_for('Find focused before switching tabs', find_entry)
        needle = 'shared-find-probe '
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', needle)
        wait_for('first tab has an active query', lambda: result('shared-find-probe live', '1 of 2', needle))

        xdotool('key', '--clearmodifiers', 'ctrl+Tab')
        wait_for('Find moves to the second tab', lambda: 'shared-find-probe secondary' in screen_text())
        xdotool('type', '--clearmodifiers', 'secondary')
        xdotool('key', '--clearmodifiers', 'Return')
        receipt = root / 'second-input'
        updated = needle + 'secondary'
        wait_for('the refinement reaches Find or the wrong PTY',
                 lambda: accessible_text(find_entry()) == updated or receipt.exists())
        assert not receipt.exists(), receipt.read_text()
        wait_for('refined search highlights the match in the second tab', lambda: result(updated, '1 of 1', updated))

        xdotool('key', '--clearmodifiers', 'ctrl+shift+Tab')
        wait_for('Find keeps its keyboard focus when switching back',
                 lambda: 'shared-find-probe live' in screen_text() and find_entry())
        assert accessible_text(find_entry()) == updated
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('closing Find restores keyboard focus to the first terminal',
                 lambda: first_named(pid, 'Shared terminal screen', Atspi.StateType.FOCUSED))
        xdotool('type', '--clearmodifiers', 'same-first-pty')
        xdotool('key', '--clearmodifiers', 'Return')
        receipt = root / 'first-input'
        wait_for('the original PTY receives input after Find closes',
                 lambda: receipt.is_file() and receipt.read_text() == 'same-first-pty')
        assert Path(f'/proc/{leader}/fd/0').readlink() == tty

        if mode == 'unified':
            live = 'shared-find-probe live'
            sibling = 'shared-find-probe split'
            xdotool('key', '--clearmodifiers', 'ctrl+shift+e')
            wait_for('second pane focused in the split', lambda: screen_view(Atspi.StateType.FOCUSED, sibling))
            xdotool('key', '--clearmodifiers', 'F7')
            wait_for('forward cycle focuses the first split pane', lambda: screen_view(Atspi.StateType.FOCUSED, live))
            xdotool('key', '--clearmodifiers', 'F8')
            wait_for('backward cycle focuses the second split pane', lambda: screen_view(Atspi.StateType.FOCUSED, sibling))
            xdotool('key', '--clearmodifiers', 'F7')
            wait_for('first split pane focused before zooming', lambda: screen_view(Atspi.StateType.FOCUSED, live))
            xdotool('key', '--clearmodifiers', 'ctrl+shift+z')
            wait_for('zoom hides the sibling pane', lambda: not screen_view(marker=sibling))
            xdotool('key', '--clearmodifiers', 'F7')
            xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
            wait_for('Find focused over the zoomed pane', find_entry)
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', live)
            wait_for('cycling while zoomed keeps Find on the visible pane', lambda: result(live, '1 of 1', live))
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', sibling)
            wait_for('the hidden sibling is outside Find scope', lambda: first_named(pid, 'No results'))
            xdotool('key', '--clearmodifiers', 'Escape')
            wait_for('closing Find returns focus to the zoomed pane', lambda: screen_view(Atspi.StateType.FOCUSED, live))
            xdotool('key', '--clearmodifiers', 'ctrl+shift+z')
            wait_for('unzoom restores the split', lambda: screen_view(marker=sibling))

            xdotool('key', '--clearmodifiers', 'ctrl+shift+f')
            wait_for('Find focused over the split', find_entry)
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', needle)
            wait_for('active query in first pane', lambda: result('shared-find-probe live', '1 of 2', needle))
            split = int((root / 'split-leader').read_text())
            assert Path(f'/proc/{split}/fd/0').readlink() != tty
            split_columns = pty_grid(leader).columns
            os.kill(split, signal.SIGTERM)
            wait_for('the exited pane disappears and the survivor expands',
                     lambda: not screen_view(marker=sibling)
                     and pty_grid(leader).columns > split_columns)

            xdotool('type', '--clearmodifiers', 'live')
            xdotool('key', '--clearmodifiers', 'Return')
            updated = needle + 'live'
            receipt = root / 'first-next-input'
            wait_for('split exit preserves search typing',
                     lambda: accessible_text(find_entry()) == updated or receipt.exists())
            assert not receipt.exists(), receipt.read_text()
            wait_for('surviving pane highlights the refined result', lambda: result(updated, '1 of 1', updated))
            xdotool('key', '--clearmodifiers', 'Escape')
            wait_for('closing Find focuses the surviving split PTY',
                     lambda: screen_view(Atspi.StateType.FOCUSED, 'shared-find-probe live'))
            xdotool('type', '--clearmodifiers', 'same-pty-after-split-exit')
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('the surviving PTY accepts intentional input after the exit',
                     lambda: receipt.is_file() and receipt.read_text() == 'same-pty-after-split-exit')
            assert Path(f'/proc/{leader}/fd/0').readlink() == tty
            print('Anvil Unified Find kept keyboard focus when an inactive split pane exited.')

            hidden = 'zoom-hidden probe'
            survivor = 'zoom-survivor probe'
            xdotool('key', '--clearmodifiers', 'ctrl+shift+e')
            wait_for('new sibling before zoom', lambda: screen_view(Atspi.StateType.FOCUSED, hidden))
            xdotool('key', '--clearmodifiers', 'ctrl+shift+d')
            wait_for('nested sibling before zoom', lambda: screen_view(Atspi.StateType.FOCUSED, survivor))
            survivor_pid = int((root / 'split-survivor-leader').read_text())
            survivor_tty = Path(f'/proc/{survivor_pid}/fd/0').readlink()
            xdotool('key', '--clearmodifiers', 'F7')
            wait_for('original pane focused before zoom', lambda: screen_view(Atspi.StateType.FOCUSED, live))
            split_columns = pty_grid(leader).columns
            xdotool('key', '--clearmodifiers', 'ctrl+shift+z')
            wait_for('zoom hides both siblings and widens the original pane',
                     lambda: not screen_view(marker=hidden) and not screen_view(marker=survivor)
                     and pty_grid(leader).columns > split_columns)
            zoomed = pty_grid(leader)
            hidden_pid = int((root / 'split-hidden-leader').read_text())
            os.kill(hidden_pid, signal.SIGTERM)
            wait_for('the hidden shell is reaped', lambda: not Path(f'/proc/{hidden_pid}').exists())
            time.sleep(.3)
            assert not screen_view(marker=survivor)
            assert pty_grid(leader) == zoomed
            assert screen_view(Atspi.StateType.FOCUSED, live)
            xdotool('key', '--clearmodifiers', 'ctrl+shift+z')
            wait_for('explicit unzoom restores the remaining split',
                     lambda: screen_view(marker=survivor) and not screen_view(marker=hidden))
            assert Path(f'/proc/{survivor_pid}/fd/0').readlink() == survivor_tty
            print('Anvil hidden split exit preserved zoom and PTY size until explicit unzoom.')
    print(f'Anvil native shared Find passed mode={mode}, legacy_environment={legacy_environment}, '
          'live and archived hits, Next/Previous, tab-switch focus and same PTY input after Escape.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--mode', choices=('vte', 'unified'), default='unified')
    parser.add_argument('--legacy-environment', action='store_true')
    start_accessibility()
    with tempfile.TemporaryDirectory(prefix='anvil-shared-find-') as directory:
        args = parser.parse_args()
        run(args.binary.resolve(strict=True), Path(directory), args.mode, args.legacy_environment)
