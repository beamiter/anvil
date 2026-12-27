#!/usr/bin/env python3
"""Exercise output comparisons from live Block, Chat and Unified searches under Xvfb."""
import argparse
import json
from pathlib import Path
import runpy
import subprocess
import tempfile

from native import Atspi, accessible_text, application_nodes, start_accessibility, wait_for
from native_jsh import application, send, shared_screen, window_for, xdotool

workspace_test = Path(__file__).with_name('test-workspace-focus-native.py')
native_environment = runpy.run_path(str(workspace_test))['native_environment']


def resize(window, find_control, width, height):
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
    return wait_for(f'{find_control.__name__} at {width}x{height}', allocated)


def run(binary, root, mode):
    # The canonical PTY reader never executes input. Three separated edits
    # distinguish a jump to either end from a single step through changes.
    shell = root / 'shell'
    shell.write_text(r'''#!/usr/bin/python3
from pathlib import Path
prompt = '\x1b]133;A\x07compare> \x1b]133;B\x07'
for i, (folder, value) in enumerate((
        ('Other', 'manual'), ('Beam', 'older'), ('Beam', 'nearest'),
        ('beam', 'wrong-folder'), ('Beam', 'current')), start=1):
    cmd = input(prompt)
    print(f'\x1b]133;C;id=run-{i};cmdline_url={cmd};cwd_url=%2Fwork%2F{folder}%20Project\x07context')
    print('result-' + value)
    print('middle')
    print(r'++ extra\path-' + value)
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
    with application(binary, config, native_environment(root), root / 'anvil.log', restore=False) as process:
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

        def query_cursor():
            text = entry.get_text_iface()
            selections = [Atspi.Text.get_selection(text, i) for i in range(Atspi.Text.get_n_selections(text))]
            return Atspi.Text.get_caret_offset(text), [(s.start_offset, s.end_offset) for s in selections]

        sizes = ((400, 640), (1200, 720))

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
            expected = f'context\nresult-{value}\nmiddle\n++ extra\\path-{value}'.encode()
            wait_for(f'context for {value}', lambda: clipboard() == expected)
            key('Escape')
            entry = wait_for('query restored after reviewing context', focused_query)
            assert query_cursor() == cursor, (cursor, query_cursor())
            if primary is not None:
                check_primary(primary)
            assert not receipt.exists()

        def check_copies(previous, current):
            # The middle addition starts with "+++" in the report. Keep
            # both literal plus signs and the displayed backslash escape.
            def lines(value):
                return (f'result-{value}', rf'++ extra\\path-{value}', f'tail-{value}')

            old, new = lines(previous), lines(current)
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

        def compare(previous, current, resize_primary=None):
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
                check_copies(previous, current)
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
        compare('nearest', 'current')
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
            subprocess.run(['xclip', '-selection', 'primary', '-i'], input=b'external',
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=5)
            check_primary(b'external')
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
