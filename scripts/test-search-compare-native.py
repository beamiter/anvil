#!/usr/bin/env python3
"""Exercise output comparisons from live Block, Chat and Unified searches under Xvfb."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import runpy
import subprocess
import tempfile

from native import Atspi, accessible_text, application_nodes, start_accessibility, wait_for
from native_jsh import application, send, shared_screen, window_for, xdotool

workspace_test = Path(__file__).with_name('test-workspace-focus-native.py')
native_environment = runpy.run_path(str(workspace_test))['native_environment']


@contextmanager
def comparison_app(binary, config):
    # The GUI can start a detached host that outlives --no-restore. Own a
    # private one, keeping the Unix socket path short even with a long TMPDIR.
    root = config.parent
    env = native_environment(root)
    with tempfile.TemporaryDirectory(prefix='anvil-host-', dir='/tmp') as state:
        env['JTERM_WORKSPACE_STATE_DIR'] = state
        socket = Path(state) / 'run/host.sock'
        host = subprocess.Popen([binary, '--jterm-session-host'], cwd=root, env=env,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
        try:
            def ready():
                if host.poll() is not None:
                    raise RuntimeError(f'Private session host exited with status {host.returncode}')
                return socket.is_socket()

            wait_for('private session host', ready)
            with application(binary, config, env, root / 'anvil.log', restore=False) as process:
                yield process
            if host.poll() is not None:
                raise RuntimeError('Private session host exited during the test')
        finally:
            host.terminate()
            try:
                host.wait(timeout=5)
            except subprocess.TimeoutExpired:
                host.kill()
                host.wait()


def resize(window, find_control, width, height, *, replace_query=None):
    # A sheet can replace its controls after the X window has already resized.
    # Wait for the new GTK allocation and refetch the live control together.
    def allocated():
        control = find_control()
        frame = control
        while frame and frame.get_role() != Atspi.Role.FRAME:
            frame = frame.get_parent()
        if frame:
            size = frame.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            bounds = control.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            if (size.width, size.height) == (width, height) and bounds.width > 0 and bounds.height > 0:
                return control

    xdotool('windowsize', '--sync', window, str(width), str(height))
    if replace_query is not None:
        # Send the edit before waiting for GTK to remap the query entry.
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', '--delay', '2', replace_query)
    return wait_for(f'{find_control.__name__} at {width}x{height}', allocated)


def run(binary, root, mode):
    # The canonical PTY reader never executes input. Three separated edits
    # distinguish a jump to either end from a single step through changes.
    shell = root / 'shell'
    shell.write_text(r'''#!/usr/bin/python3
from pathlib import Path
prompt = '\x1b]133;A\x07compare> \x1b]133;B\x07'
for i, (folder, value, prefix) in enumerate((
        ('Other', 'manual', '--'), ('Beam', 'older', '--'), ('Beam', 'nearest', '--'),
        ('beam', 'wrong-folder', '++'), ('Beam', 'current', '++')), start=1):
    cmd = input(prompt)
    print(f'\x1b]133;C;id=run-{i};cmdline_url={cmd};cwd_url=%2Fwork%2F{folder}%20Project\x07context')
    print('result-' + value)
    for n in range(1, 10):
        print(f'检查 {n} · 成功 🦀')
    print(prefix + r' extra\path-' + value)
    print('separator')
    print('tail-' + value)
    print('end')
    print(f'\x1b]133;D;0;id=run-{i}\x07', end='', flush=True)
    Path(__file__).with_name('completed').write_text(str(i))
Path(__file__).with_name('receipt').write_text(input(prompt))
input()
''')
    shell.chmod(0o700)
    config = root / 'anvil.toml'
    config.write_text(
        f'shell = {json.dumps(str(shell))}\nterminal_mode = {json.dumps(mode)}\n'
        'sidebar_visible = false\nagent_workspace_enabled = false\n'
        'eva_companion_enabled = false\njsh_update_check = "never"\n'
    )
    config.chmod(0o600)
    with comparison_app(binary, config) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1200', '720')
        wait_for(f'active {mode} prompt', lambda: 'compare> ' in accessible_text(shared_screen(pid)))
        completed = root / 'completed'
        receipt = root / 'receipt'
        for i, command in enumerate(('other', 'probe', 'probe', 'probe', 'probe'), start=1):
            send(command)
            wait_for(f'completed run {i}', lambda: completed.exists() and completed.read_text() == str(i))

        def key(*keys):
            xdotool('key', '--clearmodifiers', *keys)

        def status_value(node):
            # GTK 4.14 exposes a Status label through Atspi.Text, with
            # an empty accessible name. Newer versions also supply a name.
            return accessible_text(node) or node.get_name()

        def shown(role, name):
            return next((node for node in application_nodes(pid)
                         if node.get_role() == role
                         and (status_value(node) if role == Atspi.Role.STATUS_BAR else node.get_name()) == name
                         and node.get_state_set().contains(Atspi.StateType.SHOWING)), None)

        def clipboard(selection='clipboard'):
            result = subprocess.run(['xclip', '-selection', selection, '-o'],
                                    capture_output=True, timeout=5)
            return result.stdout if result.returncode == 0 else None

        def seed_clipboard(value, selection='clipboard'):
            subprocess.run(['xclip', '-selection', selection, '-i'], input=value,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=5)
            wait_for(f'initial X11 {selection}', lambda: clipboard(selection) == value)

        def check_primary(expected):
            wait_for(f'X11 PRIMARY {expected!r}', lambda: clipboard('primary') == expected)

        def focused_query():
            return next((node for node in application_nodes(pid) if node.get_role() == Atspi.Role.ENTRY
                         and node.get_state_set().contains(Atspi.StateType.SHOWING)
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                         and node.get_attributes().get('placeholder-text', '').startswith('Browse blocks')), None)

        def copy_change():
            button = shown(Atspi.Role.PUSH_BUTTON, 'Copy change')
            if button and button.get_state_set().contains(Atspi.StateType.SENSITIVE):
                return button

        # Start typing during presentation. A second native focus grab
        # must not select and replace the beginning of the query.
        key('ctrl+shift+g')
        xdotool('type', '--clearmodifiers', 'result-')
        entry = wait_for('search query focused', focused_query)
        status = wait_for('all five search hits', lambda: accessible_text(entry) == 'result-'
                          and shown(Atspi.Role.STATUS_BAR, '1 of 5 matches'))

        def text_cursor(node):
            text = node.get_text_iface()
            selections = [Atspi.Text.get_selection(text, i) for i in range(Atspi.Text.get_n_selections(text))]
            return Atspi.Text.get_caret_offset(text), [(s.start_offset, s.end_offset) for s in selections]

        def query_cursor():
            return text_cursor(entry)

        sizes = ((400, 640), (1200, 720))

        if mode == 'block':
            # A sheet swap must not undo Ctrl+A or rewind the new caret.
            def edited_query(expected):
                node = focused_query()
                if node and accessible_text(node) == expected and text_cursor(node) == (len(expected), []):
                    return node

            for width, height in sizes * 2:
                query, hits = ('lt-manual', '1 of 1 match') if width == 400 else ('result-', '1 of 5 matches')
                resize(window, focused_query, width, height, replace_query=query)
                status = wait_for(f'{hits} for {query}', lambda: shown(Atspi.Role.STATUS_BAR, hits))
                entry = wait_for(f'query replaced with {query} and caret at end', lambda: edited_query(query))
                assert not receipt.exists()

        def resize_query(primary):
            nonlocal entry
            cursor = query_cursor()
            for width, height in sizes:
                entry = resize(window, focused_query, width, height)
                assert accessible_text(entry) == 'result-'
                assert query_cursor() == cursor, (cursor, query_cursor())
                check_primary(primary)

        def review_context(value, primary=None):
            nonlocal entry

            def copy_context():
                button = shown(Atspi.Role.PUSH_BUTTON, 'Copy context')
                if button and button.get_state_set().contains(Atspi.StateType.SENSITIVE):
                    return button

            cursor = query_cursor()
            key('alt+k')
            wait_for('matching line and neighbors', copy_context)
            if primary is not None:
                for width, height in sizes:
                    resize(window, copy_context, width, height)
                    check_primary(primary)
            key('alt+c')
            expected = f'context\nresult-{value}\n检查 1 · 成功 🦀\n检查 2 · 成功 🦀'.encode()
            wait_for(f'context for {value}', lambda: clipboard() == expected)
            key('Escape')
            entry = wait_for('query restored after reviewing context', focused_query)
            assert query_cursor() == cursor, (cursor, query_cursor())
            if primary is not None:
                check_primary(primary)
            assert not receipt.exists()

        def check_copies(previous, current, *, check_fold=False):
            # The middle pair starts with "---" and "+++" in the report.
            # Keep both literal signs and the displayed backslash escape.
            def lines(value, prefix):
                return (f'result-{value}', rf'{prefix} extra\\path-{value}', f'tail-{value}')

            old, new = lines(previous, '--'), lines(current, '++')
            edits = '\n'.join(f'-{a}\n+{b}\n' for a, b in zip(old, new))
            added = '\n'.join(new) + '\n'
            removed = '\n'.join(old) + '\n'
            # Use keysyms so the layout determines which keys need Shift.
            # Alternate payloads to catch shortcuts that leave a stale copy.
            for shortcut, expected in (
                    ('alt+a', edits), ('alt+plus', added), ('alt+minus', removed),
                    ('alt+equal', added), ('alt+KP_Subtract', removed), ('alt+KP_Add', added)):
                key(shortcut)
                wait_for(f'exact clipboard after {shortcut}', lambda: clipboard() == expected.encode())
            if check_fold:
                check_fold_selection(old, new)

        def check_fold_selection(old, new):
            report = wait_for('focused comparison text', lambda: next((
                node for node in application_nodes(pid) if node.get_role() == Atspi.Role.TEXT
                and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                and '@@ -' in accessible_text(node)), None))
            # GTK 4.14 lacks AT-SPI selection setters for GtkTextView.
            # Enable caret navigation and select the last shared line
            # from just after its one-character diff prefix.
            sample = '检查 9 · 成功 🦀'
            original = accessible_text(report)
            start = original.index(sample)
            down = ['Down'] * original.count('\n', 0, start)
            key('F7', 'ctrl+Home', *down, 'Right', 'shift+End')
            wait_for('selected shared line', lambda: text_cursor(report) == (
                start + len(sample), [(start, start + len(sample))]))

            def check_range(offset):
                expected = (offset + len(sample), [(offset, offset + len(sample))])
                assert text_cursor(report) == expected, (expected, text_cursor(report))
                check_primary(sample.encode())
                seed_clipboard(b'not the selection')
                key('ctrl+c')
                wait_for('copied selected report text', lambda: clipboard() == sample.encode())

            def check_change_sides():
                # The shared line stays selected. Each shortcut must copy
                # just one side of the highlighted change, including its LF.
                for jump, before, after in zip(('alt+Home', 'F3', 'F3'), old, new):
                    key(jump, 'alt+Right')
                    wait_for(f'added line {after!r}', lambda: clipboard() == (after + '\n').encode())
                    key('alt+Left')
                    wait_for(f'removed line {before!r}', lambda: clipboard() == (before + '\n').encode())
                key('alt+Home')

            check_range(start)
            check_change_sides()
            key('alt+f')
            wait_for('folded context', lambda: 'unchanged lines folded' in accessible_text(report))
            folded_start = accessible_text(report).index(sample)
            assert folded_start < start
            check_range(folded_start)
            check_change_sides()
            key('alt+f')
            wait_for('expanded context', lambda: accessible_text(report) == original)
            check_range(start)

        def compare(previous, current, resize_primary=None, check_fold=False):
            nonlocal entry
            cursor = query_cursor()
            key('alt+r')
            wait_for('comparison ready', copy_change)
            if resize_primary is not None:
                for width, height in sizes:
                    resize(window, copy_change, width, height)
                    check_primary(resize_primary)
                    if width == 400:
                        check_copies(previous, current)
                key('alt+End', 'alt+c')
                tail = f'-tail-{previous}\n+tail-{current}\n'.encode()
                wait_for('copied last change', lambda: clipboard() == tail)
                key('alt+Home')
            else:
                check_copies(previous, current, check_fold=check_fold)
            key('alt+c')
            expected = f'-result-{previous}\n+result-{current}\n'.encode()
            wait_for(f'copied {previous} to {current} in session order', lambda: clipboard() == expected)
            key('Escape')
            entry = wait_for('comparison returned to the query', focused_query)
            assert accessible_text(entry) == 'result-'
            assert query_cursor() == cursor, (cursor, query_cursor())
            if resize_primary is not None:
                check_primary(resize_primary)
            assert not receipt.exists()

        def select_folder(folder):
            key('alt+p', 'ctrl+a')
            xdotool('type', '--clearmodifiers', folder)
            key('Return')
            wait_for(f'one result in {folder}', lambda: status_value(status) == '1 of 1 match')

        # Skip the intervening run in a different case-sensitive folder.
        key('ctrl+End')
        wait_for('latest hit', lambda: status_value(status) == '5 of 5 matches')
        assert query_cursor() == (len('result-'), []), query_cursor()
        review_context('current')
        compare('nearest', 'current', check_fold=mode == 'block')
        key('alt+b')
        baseline = wait_for('pinned current run', lambda: shown(Atspi.Role.PUSH_BUTTON, 'Clear baseline'))
        key('alt+r')
        wait_for('self comparison rejected', lambda: 'two different blocks' in status_value(status))

        # The baseline is newer, has a different command and disappears
        # from the filtered list. The report must still show it second.
        select_folder('Other')
        compare('manual', 'current')
        key('alt+b')
        wait_for('baseline cleared', lambda: baseline.get_name() == 'Set baseline')
        key('alt+r')
        wait_for('no earlier run', lambda: 'No earlier retained run' in status_value(status))
        # Reverse the roles. The baseline is now the earlier run.
        key('alt+b')
        wait_for('pinned older run', lambda: baseline.get_name() == 'Clear baseline')
        select_folder('beam Project')
        reverse = None
        if mode == 'block':
            # Moving a caret-only query to another sheet must leave a
            # different application's PRIMARY selection alone.
            key('End', 'Left', 'Left')
            wait_for('unselected query', lambda: query_cursor() == (5, []))
            seed_clipboard(b'external', 'primary')
            resize_query(b'external')

            # Some GTK versions serve an empty string for a backward
            # selection. Preserve that provider and test the bytes via Ctrl+C.
            key('shift+Left', 'shift+Left')
            wait_for('backward query selection', lambda: query_cursor()[1] == [(3, 5)])
            reverse = clipboard('primary')
            assert reverse in (b'ul', b''), reverse
            resize_query(reverse)
        compare('manual', 'wrong-folder', resize_primary=reverse)
        if mode == 'block':
            key('ctrl+c')
            wait_for('backward selection copied', lambda: clipboard() == b'ul')
            key('shift+Left', 'ctrl+c')
            wait_for('selection extended left', lambda: clipboard() == b'sul')

            key('Home', 'shift+Right', 'shift+Right', 'shift+Right')
            partial = (3, [(0, 3)])
            wait_for('selected query prefix', lambda: query_cursor() == partial)
            check_primary(b'res')
            resize_query(b'res')
            review_context('wrong-folder', b'res')
            key('ctrl+c')
            wait_for('query selection after resize', lambda: clipboard() == b'res')
            compare('manual', 'wrong-folder', resize_primary=b'res')
            key('ctrl+c')
            wait_for('query selection after comparison resize', lambda: clipboard() == b'res')
            print('Anvil kept the query selection while resizing search and comparison dialogs.')
        key('Escape')
        wait_for('terminal focus restored', lambda: shared_screen(pid))
        assert not receipt.exists()
        send('deliberate')
        wait_for('deliberate input only', lambda: receipt.exists() and receipt.stat().st_size)
        assert receipt.read_bytes() == b'deliberate', receipt.read_bytes()
        print(f'Anvil {mode} compared nearest and pinned runs without leaking input into the PTY.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    args = parser.parse_args()
    start_accessibility()
    for mode in ('block', 'chat', 'unified'):
        with tempfile.TemporaryDirectory(prefix=f'anvil-{mode}-compare-') as directory:
            run(args.binary.resolve(strict=True), Path(directory), mode)
