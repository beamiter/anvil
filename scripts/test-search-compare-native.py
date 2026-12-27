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


def run(binary, root, mode):
    # The canonical PTY reader never executes input. Keep the changed line
    # between identical lines so copied edits have unambiguous delimiters.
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
        xdotool('windowsize', '--sync', window_for(pid), '1200', '720')
        wait_for(f'active {mode} prompt', lambda: 'compare> ' in accessible_text(shared_screen(pid)))
        completed = root / 'completed'
        receipt = root / 'receipt'
        for i, command in enumerate(('other', 'probe', 'probe', 'probe', 'probe'), start=1):
            send(command)
            wait_for(f'completed run {i}', lambda: completed.exists() and completed.read_text() == str(i))

        def key(*keys):
            xdotool('key', '--clearmodifiers', *keys)

        def shown(role, name):
            return next((node for node in application_nodes(pid)
                         if node.get_role() == role and node.get_name() == name
                         and node.get_state_set().contains(Atspi.StateType.SHOWING)), None)

        def clipboard():
            return subprocess.run(['xclip', '-selection', 'clipboard', '-o'],
                                  capture_output=True, timeout=5).stdout

        # Start typing during presentation. A second native focus grab
        # must not select and replace the beginning of the query.
        key('ctrl+shift+g')
        xdotool('type', '--clearmodifiers', 'result-')
        entry = wait_for('search query focused', lambda: next((
            node for node in application_nodes(pid) if node.get_role() == Atspi.Role.ENTRY
            and node.get_state_set().contains(Atspi.StateType.FOCUSED)
            and node.get_attributes().get('placeholder-text', '').startswith('Browse blocks')), None))
        status = wait_for('all five search hits', lambda: accessible_text(entry) == 'result-'
                          and shown(Atspi.Role.STATUS_BAR, '1 of 5 matches'))

        def query_cursor():
            text = entry.get_text_iface()
            return Atspi.Text.get_caret_offset(text), Atspi.Text.get_n_selections(text)

        def compare(previous, current):
            cursor = query_cursor()
            key('alt+r')
            wait_for('comparison ready', lambda: (button := shown(Atspi.Role.PUSH_BUTTON, 'Copy change'))
                     and button.get_state_set().contains(Atspi.StateType.SENSITIVE))
            key('alt+c')
            expected = f'-result-{previous}\n+result-{current}\n'.encode()
            wait_for(f'copied {previous} to {current} in session order', lambda: clipboard() == expected)
            key('Escape')
            wait_for('comparison returned to the same query', lambda:
                     entry.get_state_set().contains(Atspi.StateType.FOCUSED)
                     and accessible_text(entry) == 'result-')
            assert query_cursor() == cursor, (cursor, query_cursor())
            assert not receipt.exists()

        def select_folder(folder):
            key('alt+p', 'ctrl+a')
            xdotool('type', '--clearmodifiers', folder)
            key('Return')
            wait_for(f'one result in {folder}', lambda: status.get_name() == '1 of 1 match')

        # Skip the intervening run in a different case-sensitive folder.
        key('ctrl+End')
        wait_for('latest hit', lambda: status.get_name() == '5 of 5 matches')
        assert query_cursor() == (len('result-'), 0), query_cursor()
        compare('nearest', 'current')
        key('alt+b')
        baseline = wait_for('pinned current run', lambda: shown(Atspi.Role.PUSH_BUTTON, 'Clear baseline'))
        key('alt+r')
        wait_for('self comparison rejected', lambda: 'two different blocks' in status.get_name())

        # The baseline is newer, has a different command and disappears
        # from the filtered list. The report must still show it second.
        select_folder('Other')
        compare('manual', 'current')
        key('alt+b')
        wait_for('baseline cleared', lambda: baseline.get_name() == 'Set baseline')
        key('alt+r')
        wait_for('no earlier run', lambda: 'No earlier retained run' in status.get_name())
        # Reverse the roles. The baseline is now the earlier run.
        key('alt+b')
        wait_for('pinned older run', lambda: baseline.get_name() == 'Clear baseline')
        select_folder('beam Project')
        compare('manual', 'wrong-folder')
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
