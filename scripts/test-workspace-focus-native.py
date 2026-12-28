#!/usr/bin/env python3
"""Verify workspace focus, keyboard selection, history recall, and Files editing after tab exit."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from native import Atspi, accessible_text, application_nodes, first_named, start_accessibility, wait_for
from native_jsh import application, send, shared_screen, window_for, xdotool


def native_environment(root):
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(('JSH_', 'JTERM_SHARED_'))
           and key not in ('ANVIL_SHELL', 'ANVIL_HISTORY_PATH', 'ANVIL_COMMAND_HISTORY_PATH', 'BASH_ENV')}
    for key in ('HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'XDG_STATE_HOME', 'XDG_RUNTIME_DIR'):
        directory = root / key
        directory.mkdir(mode=0o700)
        env[key] = str(directory)
    # Use GTK's own Unicode preedit for the Enter and Escape candidate checks.
    env.update(GDK_BACKEND='x11', GSK_RENDERER='cairo', GTK_A11Y='atspi', GTK_IM_MODULE='gtk-im-context-simple')
    return env


@contextmanager
def workspace_application(binary, config):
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
    # AdwApplicationWindow gained a 360px minimum in libadwaita 1.6.
    # Still request 320px to exercise the narrower sheet on older hosts.
    widths = (320, 360) if width == 320 else (width,)

    def allocated():
        control = find_control()
        frame = control
        while frame and frame.get_role() != Atspi.Role.FRAME:
            frame = frame.get_parent()
        if frame:
            size = frame.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            bounds = control.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            if size.width in widths and size.height == height and bounds.width > 0 and bounds.height > 0:
                return control

    xdotool('windowsize', '--sync', window, str(width), str(height))
    if replace_query is not None:
        # Send the edit before waiting for GTK to remap the query entry.
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', '--delay', '2', replace_query)
    return wait_for(f'{find_control.__name__} at {width}x{height}', allocated)


def run_card_selection(binary, root, mode):
    # A canonical PTY reader retains any leaked escape sequences verbatim.
    # A line editor could instead interpret them as history or cursor motion.
    shell = root / 'shell'
    shell.write_text(
        '#!/usr/bin/python3\n'
        'from pathlib import Path\n'
        "prompt = '\\x1b]133;A\\x07select> \\x1b]133;B\\x07'\n"
        'for i, loc in enumerate(("src/probe.cs(8,3)", "src/probe.cs:8:3"), start=1):\n'
        '    cmd = input(prompt)\n'
        '    folder = ("Beam%20Project", "beam%20Project")[i - 1]\n'
        "    print(f'\\x1b]133;C;id=probe-{i};cmdline_url={cmd};cwd_url=%2Fwork%2F{folder}%2Fsrc\\x07{loc}: result-{i}')\n"
        "    print('probe details', 'extra context', sep='\\n')\n"
        "    print(f'\\x1b]133;D;0;id=probe-{i}\\x07', end='')\n"
        "Path(__file__).with_name('receipt').write_text(input(prompt))\n"
        'input()\n'
    )
    shell.chmod(0o700)
    config = root / 'anvil.toml'
    config.write_text(
        f'shell = {json.dumps(str(shell))}\nterminal_mode = {json.dumps(mode)}\n'
        'sidebar_visible = false\nagent_workspace_enabled = false\n'
        'eva_companion_enabled = false\njsh_update_check = "never"\n'
    )
    config.chmod(0o600)
    with workspace_application(binary, config) as process:
        pid = process.pid
        main_window = window_for(pid)
        xdotool('windowsize', '--sync', main_window, '1200', '720')

        one = 'Review selected block'
        two = 'Review 2 selected blocks'

        def review_button():
            return next((name for node in application_nodes(pid)
                         if node.get_role() == Atspi.Role.PUSH_BUTTON
                         and (name := node.get_name()) in (one, two)
                         and node.get_state_set().contains(Atspi.StateType.SHOWING)), None)

        wait_for(f'active {mode} prompt', lambda: 'select> ' in accessible_text(shared_screen(pid)))
        for cmd in ('first', 'second'):
            send(cmd)
            wait_for(f'completed card for {cmd}', lambda command=cmd: any(
                node.get_name() == 'Completed command' and accessible_text(node) == command
                for node in application_nodes(pid)))

        if mode == 'block':
            def enabled_button(name):
                return next((node for node in application_nodes(pid)
                             if node.get_role() == Atspi.Role.PUSH_BUTTON and node.get_name() == name
                             and node.get_state_set().contains(Atspi.StateType.SHOWING)
                             and node.get_state_set().contains(Atspi.StateType.SENSITIVE)), None)

            def clipboard_bytes():
                return subprocess.run(['xclip', '-selection', 'clipboard', '-o'],
                                      capture_output=True, timeout=5).stdout

            def review_results():
                xdotool('key', '--clearmodifiers', 'alt+e')
                prepare = wait_for('review search results', lambda: enabled_button('Prepare redacted/original preview'))
                assert prepare.do_action(0)
                copy = wait_for('complete redacted preview', lambda: enabled_button('Copy redacted export'))
                assert copy.do_action(0)
                raw = wait_for('redacted JSON clipboard', lambda: (data := clipboard_bytes()).startswith(b'{') and data)
                report = json.loads(raw)
                assert report['export_metadata']['privacy'] == 'redacted'
                assert all('extra context' in record['output'] for record in report['records'])
                assert b'Beam Project' not in raw and b'beam Project' not in raw
                assert enabled_button('Cancel (write nothing)').do_action(0)
                wait_for('review closed', lambda: not enabled_button('Copy redacted export'))
                # In bare Xvfb no window manager reactivates the parent window.
                xdotool('windowfocus', '--sync', main_window)
                wait_for('search still open after review', lambda: enabled_button('Export results'))
                assert not list(root.rglob('session-*.json'))
                return report

            def check_lines(description, *lines):
                wait_for('search results ready', lambda: enabled_button('Copy matches'))
                xdotool('key', '--clearmodifiers', 'alt+m')
                wait_for(description, lambda: clipboard_bytes() == b'\n'.join(lines))

            first = b'src/probe.cs(8,3): result-1'
            second = b'src/probe.cs:8:3: result-2'
            # Newest first changes only the block order. One per block
            # narrows the copy to the first match but keeps the full report.
            xdotool('key', '--clearmodifiers', 'ctrl+shift+g')
            xdotool('type', '--clearmodifiers', 'probe')
            check_lines('four hits in session order', first, b'probe details', second, b'probe details')
            xdotool('key', '--clearmodifiers', 'alt+n')
            check_lines('reverse blocks with stable lines', second, b'probe details', first, b'probe details')
            xdotool('key', '--clearmodifiers', 'alt+i')
            check_lines('one hit per block, newest first', second, first)
            report = review_results()
            assert report['export_metadata']['selection'] == {
                'kind': 'search_results', 'displayed_rows': 2, 'unique_blocks': 2,
                'at_limit': False, 'order': 'newest_first',
            }
            assert [record['cmd'] for record in report['records']] == ['second', 'first']
            print('Anvil copied one match per block and reviewed both complete runs newest first.')

            xdotool('key', '--clearmodifiers', 'ctrl+shift+u')
            xdotool('type', '--clearmodifiers', 'result-')
            check_lines('reset restores session order', first, second)
            # Only case distinguishes these two working directories. The
            # decoded space is literal and the text query stays intact.
            xdotool('key', '--clearmodifiers', 'alt+p')
            xdotool('type', '--clearmodifiers', 'Beam Project')
            wait_for('one project is ready to copy', lambda: enabled_button('Copy matches') and any(
                node.get_name() == 'Folder' and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                and node.get_text_iface() is not None and accessible_text(node) == 'Beam Project'
                for node in application_nodes(pid)))
            xdotool('key', '--clearmodifiers', 'Return', 'alt+m')
            wait_for('only the matching project reaches the clipboard',
                     lambda: clipboard_bytes() == first)
            # Two matching lines from one block. The reviewed JSON must
            # include its nonmatching context, never the other project's run.
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', 'probe')
            wait_for('two matches in the filtered block', lambda: enabled_button('Export results') and any(
                node.get_role() == Atspi.Role.STATUS_BAR and (node.get_name() or accessible_text(node)) == '1 of 2 matches'
                for node in application_nodes(pid)))
            report = review_results()
            assert report['export_metadata']['selection'] == {
                'kind': 'search_results', 'displayed_rows': 2, 'unique_blocks': 1, 'at_limit': False,
            }
            assert [record['cmd'] for record in report['records']] == ['first']
            assert 'result-2' not in report['records'][0]['output']
            print('Anvil reviewed two search hits as one redacted block with context and wrote no file.')
            xdotool('key', '--clearmodifiers', 'Escape')
            wait_for('closing block search restores the prompt', lambda: shared_screen(pid))

            xdotool('key', '--clearmodifiers', 'ctrl+shift+space')
            wait_for('Quick Select has source locations', lambda: enabled_button('Copy locations'))
            xdotool('key', '--clearmodifiers', 'alt+l')
            wait_for('normalized locations collapse both diagnostics and return focus',
                     lambda: clipboard_bytes() == b'src/probe.cs:8:3' and shared_screen(pid))
            # Type before the sheet has mapped. A dropped prefix could still
            # produce the expected name here, so check the live edit as well.
            def quick_filter():
                return first_named(pid, 'Filter Quick Select results', Atspi.StateType.FOCUSED)

            xdotool('key', '--clearmodifiers', 'ctrl+shift+space')
            xdotool('type', '--clearmodifiers', '--delay', '2', 'ext:cs')
            wait_for('opening query prefix', lambda: accessible_text(quick_filter()) == 'ext:cs')
            assert accessible_text(resize(main_window, quick_filter, 320, 480)) == 'ext:cs'
            xdotool('key', '--clearmodifiers', 'ctrl+F1')
            wait_for('compact shortcuts guide', lambda: first_named(pid, 'Keyboard shortcuts'))
            xdotool('key', '--clearmodifiers', 'Page_Down', 'Escape')
            wait_for('filter after shortcuts', lambda: accessible_text(quick_filter()) == 'ext:cs')
            xdotool('keydown', 'Alt_L', 'keydown', 'n', 'keyup', 'Alt_L', 'sleep', '1.3', 'keyup', 'n')
            wait_for('one file name for both diagnostics', lambda:
                     clipboard_bytes() == b'probe.cs' and shared_screen(pid))
            # Both diagnostic formats refer to one path. In the compact
            # picker Alt+A must copy one quoted argument and return focus.
            xdotool('key', '--clearmodifiers', 'ctrl+shift+space')
            wait_for('compact Quick Select query', quick_filter)
            xdotool('type', '--clearmodifiers', 'ext:cs')
            wait_for('filtered shell arguments', lambda: accessible_text(quick_filter()) == 'ext:cs'
                     and enabled_button('Copy shell arguments'))
            xdotool('key', '--clearmodifiers', 'alt+a')
            wait_for('one quoted file argument for both diagnostics', lambda:
                     clipboard_bytes() == b"'src/probe.cs'" and shared_screen(pid))
            resize(main_window, lambda: shared_screen(pid), 1200, 720)
            assert not (root / 'receipt').exists()
            print('Anvil copied matching lines, a folder match, one source location, a file name and a quoted argument.')

        xdotool('key', '--clearmodifiers', 'ctrl+Up')
        wait_for('Ctrl+Up selects one card', lambda: review_button() == one)
        xdotool('key', '--clearmodifiers', 'shift+Up')
        wait_for('Shift+Up extends the selection', lambda: review_button() == two)
        xdotool('key', '--clearmodifiers', 'shift+Down')
        wait_for('Shift+Down contracts the selection', lambda: review_button() == one)
        xdotool('key', '--clearmodifiers', 'Up', 'shift+Down')
        wait_for('plain Up moves the anchor to the first card', lambda: review_button() == two)
        # Cancel an IME candidate before dismissing the selection. Contracting
        # it once more verifies that the same selection survived composition.
        xdotool('key', '--clearmodifiers', 'ctrl+shift+u', '4', '1', 'Escape', 'shift+Up')
        wait_for('the first Escape cancels only the Unicode candidate', lambda: review_button() == one)
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('the second Escape leaves selection and restores the prompt',
                 lambda: shared_screen(pid) and review_button() is None)
        send('deliberate')
        receipt = root / 'receipt'
        wait_for(f'the {mode} PTY receives deliberate input', lambda: receipt.exists() and receipt.stat().st_size)
        assert receipt.read_bytes() == b'deliberate', receipt.read_bytes()
        print(f'Anvil {mode} selection extended and contracted without leaking keys into the PTY.')


def run(binary, root, mode):
    shell = root / 'shell'
    shell.write_text(
        '#!/usr/bin/python3\n'
        'from pathlib import Path\n'
        'import os\n'
        'import signal\n'
        'root = Path(__file__).parent\n'
        "slot = 'second' if (root / 'first.pid').exists() else 'first'\n"
        'def retitle(*_):\n'
        "    title = (root / f'{slot}.title').read_text()\n"
        "    print(f'\\x1b]0;{title}\\x07', end='', flush=True)\n"
        'signal.signal(signal.SIGUSR1, retitle)\n'
        "(root / f'{slot}.pid').write_text(str(os.getpid()))\n"
        "print(f'\\x1b]0;workspace-tab-{slot}\\x07workspace-focus-probe {slot}', flush=True)\n"
        "(root / f'{slot}.input').write_text(input())\n"
        "(root / f'{slot}.history-input').write_text(input())\n"
        "(root / f'{slot}.clipboard-input').write_text(input())\n"
        'input()\n'
    )
    shell.chmod(0o700)
    recalled = 'echo palette-retained-review-marker'
    history = root / 'history.jsonl'
    successful = 'echo successful-review-marker'
    interrupted = 'echo interrupted-review-marker'
    other_case = 'echo successful-Review-marker'
    # The retry succeeded. Its earlier interruption must not match exit 130.
    runs = [
        (successful, 130, '/work/beam project'),
        (recalled, 1, '/work/beam project/src'),
        (successful, 0, '/work/retry'),
        (other_case, 0, '/work/beam project/tests'),
        (interrupted, 130, '/work/Beam Project'),
    ]
    history.write_text(''.join(json.dumps({'command': command, 'exit_code': code, 'cwd': cwd}) + '\n'
                               for command, code, cwd in runs))
    history.chmod(0o600)
    config = root / 'anvil.toml'
    config.write_text(
        f'shell = {json.dumps(str(shell))}\nterminal_mode = {json.dumps(mode)}\n'
        'command_history_enabled = true\n'
        f'command_history_path = {json.dumps(str(history))}\n'
        'sidebar_visible = true\nsidebar_view = "tabs"\n'
        'agent_workspace_enabled = false\nagent_tasks_enabled = true\n'
        'eva_companion_enabled = false\njsh_update_check = "never"\n'
        '[keybindings]\ntoggle_command_palette = "F9"\ntoggle_tasks_panel = "F8"\n'
    )
    config.chmod(0o600)
    original_config = config.read_text()

    with workspace_application(binary, config) as process:
        pid = process.pid
        window = window_for(pid)
        xdotool('windowsize', '--sync', window, '1200', '720')

        def screen(slot, state=Atspi.StateType.SHOWING):
            return next((node for node in application_nodes(pid)
                         if node.get_name() == 'Shared terminal screen'
                         and node.get_state_set().contains(state)
                         and f'workspace-focus-probe {slot}' in accessible_text(node)), None)

        def filter_entry(state=Atspi.StateType.FOCUSED):
            return next((node for node in application_nodes(pid)
                         if node.get_name() == 'Filter loaded files by name or relative path'
                         and node.get_state_set().contains(state)
                         and node.get_text_iface() is not None), None)

        def tab_filter():
            return next((node for node in application_nodes(pid)
                         if node.get_role() == Atspi.Role.ENTRY
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                         and node.get_attributes().get('placeholder-text') == 'Filter tabs…'), None)

        def showing(name, role=None):
            return any(node.get_name() == name and (role is None or node.get_role() == role)
                       and node.get_state_set().contains(Atspi.StateType.SHOWING)
                       for node in application_nodes(pid))

        def session_search(state=Atspi.StateType.FOCUSED):
            return next((node for node in application_nodes(pid)
                         if node.get_role() == Atspi.Role.ENTRY
                         and node.get_state_set().contains(state)
                         and node.get_attributes().get('placeholder-text') == 'Search…'), None)

        def search_fully_visible():
            field = session_search()
            if not field:
                return False
            # Navigation reparents between the dock and drawer. Query its
            # current ancestors instead of AT-SPI's cached docked parent.
            dynamic = Atspi.Cache.STATES | Atspi.Cache.CHILDREN | Atspi.Cache.NAME | Atspi.Cache.PARENT
            field.get_application().set_cache_mask(Atspi.Cache(Atspi.Cache.DEFAULT & ~dynamic))
            bounds = field.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
            parent = field.get_parent()
            while parent:
                if parent.get_role() in (Atspi.Role.SCROLL_PANE, Atspi.Role.VIEWPORT):
                    view = parent.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
                    if bounds.y < view.y - 1 or bounds.y + bounds.height > view.y + view.height + 1:
                        return False
                parent = parent.get_parent()
            return bounds.height > 0

        def activate(name):
            button = wait_for(name, lambda: next((node for node in application_nodes(pid)
                              if node.get_name() == name
                              and node.get_role() in (Atspi.Role.PUSH_BUTTON, Atspi.Role.TOGGLE_BUTTON)
                              and node.get_state_set().contains(Atspi.StateType.SHOWING)), None))
            assert button.do_action(0), name

        wait_for('first tab has its own terminal transcript', lambda: screen('first', Atspi.StateType.FOCUSED))

        if mode == 'unified':
            def block_search():
                return next((node for node in application_nodes(pid)
                             if node.get_role() == Atspi.Role.ENTRY
                             and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                             and node.get_text_iface() is not None
                             and node.get_attributes().get('placeholder-text', '').startswith('Browse blocks')), None)

            # Send input with the opening chord, before waiting for the sheet to map.
            xdotool('key', '--clearmodifiers', '--delay', '2', 'ctrl+shift+g', 'x', 'y', 'z')
            wait_for('cross-block search captures the first keys during opening',
                     lambda: (field := block_search()) and accessible_text(field) == 'xyz')
            xdotool('key', '--clearmodifiers', 'Home', 'a', 'End', 'b')
            wait_for('Home and End edit a nonempty query',
                     lambda: (field := block_search()) and accessible_text(field) == 'axyzb')
            xdotool('key', '--clearmodifiers', 'Left', 'ctrl+Home', 'ctrl+End', 'c')
            wait_for('Jumping through results leaves the caret alone',
                     lambda: (field := block_search()) and accessible_text(field) == 'axyzcb')
            xdotool('key', '--clearmodifiers', 'Escape')
            wait_for('the query closes onto its original terminal', lambda: screen('first', Atspi.StateType.FOCUSED))
            assert not (root / 'first.input').exists()
            print('Anvil captured opening search text and kept caret navigation in the query.')

        def palette_entry(prefix='Search everything'):
            return next((node for node in application_nodes(pid)
                         if node.get_role() == Atspi.Role.ENTRY
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                         and node.get_text_iface() is not None
                         and node.get_attributes().get('placeholder-text', '').startswith(prefix)), None)

        wait_for('command center advertises the configured F9 chord',
                 lambda: any(node.get_name() == 'F9' and node.get_role() == Atspi.Role.LABEL
                             and node.get_state_set().contains(Atspi.StateType.SHOWING)
                             for node in application_nodes(pid)))
        xdotool('key', '--clearmodifiers', 'F9')
        wait_for('configured F9 opens the command palette', palette_entry)
        xdotool('key', '--clearmodifiers', 'ctrl+shift+p')
        xdotool('type', '--clearmodifiers', 'palette keyboard probe')
        wait_for('the former shortcut leaves input in the palette',
                 lambda: accessible_text(palette_entry()) == 'palette keyboard probe')
        xdotool('key', '--clearmodifiers', 'F9')
        wait_for('configured F9 closes the palette onto its original PTY',
                 lambda: screen('first', Atspi.StateType.FOCUSED))
        assert not (root / 'first.input').exists()
        print('Anvil command center showed F9 and restored terminal focus after the same chord closed it.')

        if mode == 'unified':
            # The duration field can own focus before Adwaita maps the sheet.
            # GTK exposes a regular entry as TEXT on some AT-SPI versions.
            def metadata_value(name):
                return next((accessible_text(node) for node in application_nodes(pid)
                             if node.get_name() == name
                             and node.get_state_set().contains(Atspi.StateType.FOCUSED)
                             and node.get_text_iface() is not None), None)

            xdotool('key', '--clearmodifiers', '--delay', '2', 'ctrl+shift+g', 'alt+d', '2', 's')
            wait_for('Alt+D and the first duration keys survive opening', lambda: metadata_value('Duration') == '2s')
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '500ms..1.5s')
            wait_for('duration edits after mapping', lambda: metadata_value('Duration') == '500ms..1.5s')
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('duration Enter returns to the same query without jumping',
                     lambda: (field := block_search()) and accessible_text(field) == 'axyzcb')
            xdotool('key', '--clearmodifiers', '--delay', '2', 'alt+p', 's', 'r', 'c')
            wait_for('Alt+P preserves the first folder keys', lambda: metadata_value('Folder') == 'src')
            xdotool('key', '--clearmodifiers', 'Return')
            wait_for('folder Enter preserves the saved query',
                     lambda: (field := block_search()) and accessible_text(field) == 'axyzcb')
            xdotool('key', '--clearmodifiers', 'ctrl+shift+g')
            wait_for('a fresh toggle returns terminal focus', lambda: screen('first', Atspi.StateType.FOCUSED))
            assert not (root / 'first.input').exists()
            print('Anvil reopened the saved query and closed it on the next toggle.')

        # Switch the real, monitored file while the old results are still
        # mapped. A disabled index must never fall back to the previous path.
        alternate_path = root / 'alternate.jsonl'
        alternate = 'echo failed alternate-command'
        alternate_path.write_text(json.dumps({'command': alternate, 'exit_code': 2}) + '\n')
        alternate_path.chmod(0o600)

        def clipboard(text):
            subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input=text.encode(),
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=5)

        commands = {command for command, _, _ in runs}

        def visible_commands():
            # Read the positive and negative cases in one pass over the native tree.
            return {name for node in application_nodes(pid)
                    if (name := node.get_name()) in commands
                    and node.get_state_set().contains(Atspi.StateType.SHOWING)}

        def check_saved_history_filters():
            # The fuzzy letters "rvw" match all four commands, including the retry.
            xdotool('type', '--clearmodifiers', '@exit:130 rvw')
            wait_for('the latest interrupted command is the only exit 130 match',
                     lambda: visible_commands() == {interrupted})
            xdotool('key', '--clearmodifiers', 'ctrl+shift+c')
            wait_for('copying an exact exit match keeps the command out of the terminal',
                     lambda: subprocess.check_output(['xclip', '-selection', 'clipboard', '-o'],
                                                     timeout=5) == interrupted.encode())

            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '@exit:1,129-131 =review-marker')
            wait_for('an exit code list and range include both saved outcomes but skip the retry',
                     lambda: visible_commands() == {recalled, interrupted})

            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '@cwd:"beam project"')
            wait_for('the saved folder ignores an older run and respects directory case',
                     lambda: visible_commands() == {recalled, other_case})
            xdotool('type', '--clearmodifiers', ' =review-marker')
            wait_for('literal command text narrows a quoted saved folder',
                     lambda: visible_commands() == {recalled})
            xdotool('key', '--clearmodifiers', 'ctrl+shift+c')
            wait_for('copying a folder match copies the command alone',
                     lambda: subprocess.check_output(['xclip', '-selection', 'clipboard', '-o'],
                                                     timeout=5) == recalled.encode())

            # The successful retry belongs to /work/retry. Pairing its latest
            # status with a directory from an older run would match it here.
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '@cwd:"beam project" exit:0 rvw')
            wait_for('both filters apply to the same saved run',
                     lambda: visible_commands() == {other_case})
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '@exit:1,129-131 cwd:"beam project" =review-marker')
            wait_for('an exit list and quoted directory also work in reverse order',
                     lambda: visible_commands() == {recalled})

            # Race the delayed search update. Neither action may use the old row.
            clipboard('invalid exit marker')
            invalid = '@cwd:"beam project" exit:1300'
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '--delay', '0', invalid)
            xdotool('key', '--clearmodifiers', 'ctrl+shift+c', 'Return')
            wait_for('a fourth digit invalidates the exit code and retires the match',
                     lambda: showing('Use exit codes from 0 to 255 without spaces, e.g. @exit:1,101,126-127 (max 64 characters)')
                     and not visible_commands() and accessible_text(palette_entry()) == invalid)
            assert subprocess.check_output(['xclip', '-selection', 'clipboard', '-o'],
                                           timeout=5) == b'invalid exit marker'
            assert not (root / 'first.input').exists()

        def check_history_reload(expected, forbidden, updated_config):
            xdotool('key', '--clearmodifiers', 'F9')
            wait_for('palette opened before history reload', palette_entry)
            if expected == recalled:
                check_saved_history_filters()
                xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '@!')
            wait_for('current history state ' + expected, lambda: showing(expected))
            assert not any(showing(value) for value in forbidden)
            if expected == recalled:
                xdotool('key', '--clearmodifiers', 'ctrl+shift+c')
                wait_for('palette copies the full failed command to the system clipboard',
                         lambda: subprocess.run(['xclip', '-selection', 'clipboard', '-o'],
                                                capture_output=True, timeout=5).stdout == recalled.encode())
                assert accessible_text(palette_entry()) == '@!'
                assert not (root / 'first.input').exists()

                # A held shortcut that opens History must never copy the
                # first result on auto-repeat, even across a live rebind.
                config.write_text(original_config + 'copy = false\nopen_history_palette = "Ctrl+Shift+C"\n')
                wait_for('history copy button drops the reassigned shortcut',
                         lambda: showing('Copy command', Atspi.Role.PUSH_BUTTON))
                clipboard('preserve clipboard')
                xdotool('key', '--clearmodifiers', 'ctrl+shift+c')
                assert accessible_text(palette_entry()) == '@!'
                assert subprocess.check_output(['xclip', '-selection', 'clipboard', '-o'],
                                               timeout=5) == b'preserve clipboard'
            config.write_text(updated_config)
            wait_for('history reload retires the previous dialog',
                     lambda: not palette_entry() and screen('first', Atspi.StateType.FOCUSED))
            assert not (root / 'first.input').exists()
            if expected == recalled:
                transcript = accessible_text(screen('first', Atspi.StateType.FOCUSED))
                assert recalled not in transcript and interrupted not in transcript
                print('Anvil copied the history command without closing the palette or typing into the PTY.')

        check_history_reload(recalled, [alternate, successful, other_case, interrupted],
                             original_config.replace('command_history_enabled = true', 'command_history_enabled = false'))
        check_history_reload('No failed commands in saved history', [recalled, alternate],
                             original_config.replace(str(history), str(alternate_path)))
        check_history_reload(alternate, [recalled], original_config)
        print('Anvil retired stale history results on disable, replacement and restore.')

        xdotool('key', '--clearmodifiers', 'ctrl+shift+t')
        wait_for('second tab is active', lambda: screen('second', Atspi.StateType.FOCUSED))
        first = int((root / 'first.pid').read_text())
        second = int((root / 'second.pid').read_text())
        tty = Path(f'/proc/{first}/fd/0').readlink()
        assert tty != Path(f'/proc/{second}/fd/0').readlink()

        xdotool('key', '--clearmodifiers', 'ctrl+Page_Up')
        wait_for('the first terminal is active before opening the picker',
                 lambda: screen('first', Atspi.StateType.FOCUSED))
        picker = wait_for('workspace session picker', lambda: next((node for node in application_nodes(pid)
                          if node.get_description() == 'Switch active workspace session'
                          and node.get_state_set().contains(Atspi.StateType.SHOWING)), None))
        anchor = picker.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        xdotool('mousemove', '--window', window, str(anchor.x + anchor.width // 2),
                str(anchor.y + anchor.height // 2), 'click', '1')
        wait_for('open native session picker', lambda: showing('OPEN SESSIONS'))

        def focused_picker_row(title):
            return next((node for node in application_nodes(pid) if node.get_name() == title
                         and node.get_role() == Atspi.Role.PUSH_BUTTON
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)), None)

        for _ in range(6):
            if focused_picker_row('workspace-tab-second'):
                break
            xdotool('key', '--clearmodifiers', 'Tab')
            time.sleep(.1)
        wait_for('keyboard traversal selects the second picker row',
                 lambda: focused_picker_row('workspace-tab-second'))
        renamed = 'workspace-tab-second-retitled'
        (root / 'second.title').write_text(renamed)
        os.kill(second, signal.SIGUSR1)
        wait_for('real PTY title updates the opened picker', lambda: showing(renamed, Atspi.Role.PUSH_BUTTON))
        assert focused_picker_row(renamed)
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('Enter still selects the focused original tab',
                 lambda: not showing('OPEN SESSIONS') and screen('second', Atspi.StateType.FOCUSED))
        assert not (root / 'first.input').exists() and not (root / 'second.input').exists()
        print('Anvil session picker kept keyboard focus on the same live row through its PTY title update.')

        xdotool('key', '--clearmodifiers', 'ctrl+Page_Up')
        wait_for('return to the first terminal', lambda: screen('first', Atspi.StateType.FOCUSED))
        xdotool('windowsize', '--sync', window, '700', '640')
        wait_for('compact navigation is initially closed', lambda: not showing('Agent Workspace'))
        for dismissal in ('ctrl+backslash', 'Escape'):
            xdotool('key', '--clearmodifiers', 'ctrl+backslash')
            wait_for('sidebar shortcut opens and focuses the compact drawer',
                     lambda: showing('Close sidebar drawer') and showing('Agent Workspace')
                     and not screen('first', Atspi.StateType.FOCUSED))
            xdotool('key', '--clearmodifiers', dismissal)
            wait_for('drawer dismissal returns to the opening terminal',
                     lambda: not showing('Close sidebar drawer') and not showing('Agent Workspace')
                     and screen('first', Atspi.StateType.FOCUSED))

        xdotool('windowsize', '--sync', window, '390', '455')
        xdotool('key', '--clearmodifiers', 'ctrl+alt+shift+g')
        wait_for('Saved Agent Sessions opens and focuses its search in compact navigation',
                 lambda: showing('Close sidebar drawer') and search_fully_visible())
        xdotool('type', '--clearmodifiers', 'provider:codex')
        wait_for('the saved session search owns typed query',
                 lambda: accessible_text(session_search()) == 'provider:codex')
        xdotool('key', '--clearmodifiers', 'ctrl+alt+shift+g')
        xdotool('type', '--clearmodifiers', 'tag:review')
        wait_for('reopening Saved Agent Sessions selects the existing query without closing',
                 lambda: showing('Close sidebar drawer') and search_fully_visible()
                 and accessible_text(session_search()) == 'tag:review')
        xdotool('key', '--clearmodifiers', 'ctrl+backslash')
        wait_for('closing Saved Agent Sessions restores the same terminal',
                 lambda: not showing('Close sidebar drawer') and screen('first', Atspi.StateType.FOCUSED))
        xdotool('windowsize', '--sync', window, '1200', '720')
        wait_for('the saved docked sidebar is visible after returning to desktop width',
                 lambda: showing('Agent Workspace') and not showing('Close sidebar drawer'))
        assert not (root / 'first.input').exists()
        print('Anvil keyboard shortcuts preserved the docked sidebar setting and focused Saved Agent Sessions in the compact drawer.')

        def activate_only_match(query, key, slot):
            # Replace a different unique match and confirm before GTK's
            # delayed search-changed. Keep the key down across focus transfer.
            xdotool('key', '--clearmodifiers', 'ctrl+a')
            xdotool('type', '--clearmodifiers', '--delay', '0', query)
            xdotool('keydown', key)
            try:
                wait_for(f'{key} focuses the current match in the terminal',
                         lambda: screen(slot, Atspi.StateType.FOCUSED) and not showing('Close sidebar drawer'))
                time.sleep(.85)  # Include X11 key repeat in the destination.
            finally:
                xdotool('keyup', key)
            assert not (root / 'first.input').exists() and not (root / 'second.input').exists()

        xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
        wait_for('docked Filter Tabs has focus', tab_filter)
        xdotool('type', '--clearmodifiers', 'workspace-tab')
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('ambiguous matches leave the filter focused',
                 lambda: tab_filter() and showing('workspace-tab-first', Atspi.Role.TOGGLE_BUTTON)
                 and showing(renamed, Atspi.Role.TOGGLE_BUTTON))
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', 'fir')
        wait_for('one matching row before IME confirmation',
                 lambda: showing('workspace-tab-first', Atspi.Role.TOGGLE_BUTTON)
                 and not showing(renamed, Atspi.Role.TOGGLE_BUTTON))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+u', '7', '3', 'Return')
        wait_for('Enter commits the Unicode candidate in the filter',
                 lambda: tab_filter() and accessible_text(tab_filter()) == 'firs')
        activate_only_match('RETITLED', 'Return', 'second')

        xdotool('windowsize', '--sync', window, '700', '640')
        wait_for('compact navigation is initially closed', lambda: not showing('Agent Workspace'))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
        wait_for('the drawer retains the active tab filter',
                 lambda: showing('Close sidebar drawer') and tab_filter()
                 and accessible_text(tab_filter()) == 'RETITLED')
        activate_only_match('FIRST', 'KP_Enter', 'first')

        def reopen_and_escape(query):
            xdotool('key', '--clearmodifiers', 'ctrl+backslash')
            # Saved Agent Sessions previously owned focus in this drawer.
            # Its search handles Escape itself, so verify the current owner.
            wait_for('the ordinary sidebar shortcut restores focus to Filter Tabs',
                     lambda: showing('Close sidebar drawer') and (entry := tab_filter())
                     and entry.get_state_set().contains(Atspi.StateType.SHOWING)
                     and accessible_text(entry) == query)
            xdotool('key', '--clearmodifiers', 'Escape')
            wait_for('Escape returns to the selected terminal',
                     lambda: not showing('Close sidebar drawer') and screen('first', Atspi.StateType.FOCUSED))

        reopen_and_escape('FIRST')
        xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
        wait_for('reopen the filter to clear it', tab_filter)
        # GTK selects the query on focus. Start composition at the end so
        # preedit does not replace the selection before we cancel it.
        xdotool('key', '--clearmodifiers', 'End', 'ctrl+shift+u', '7', '3', 'Escape')
        wait_for('Escape cancels only the IME candidate',
                 lambda: tab_filter() and accessible_text(tab_filter()) == 'FIRST')
        xdotool('key', '--clearmodifiers', 'ctrl+a', 'BackSpace')
        wait_for('clearing the query restores both rows',
                 lambda: showing('workspace-tab-first', Atspi.Role.TOGGLE_BUTTON)
                 and showing(renamed, Atspi.Role.TOGGLE_BUTTON))
        xdotool('key', '--clearmodifiers', 'ctrl+backslash')
        wait_for('the first terminal keeps focus after filter cleanup',
                 lambda: not showing('Close sidebar drawer') and screen('first', Atspi.StateType.FOCUSED))
        # Closing a focused entry via Ctrl+backslash saves its focus for the next open.
        reopen_and_escape('')
        print('Anvil Filter Tabs followed the current text in dock and drawer without repeating Enter into either PTY.')

        xdotool('windowsize', '--sync', window, '1200', '720')
        wait_for('the sidebar docks again', lambda: showing('Agent Workspace'))

        xdotool('key', '--clearmodifiers', 'ctrl+Page_Down')
        wait_for('second tab is active', lambda: screen('second', Atspi.StateType.FOCUSED))
        activate('Files')
        activate('Filter files')
        wait_for('Files filter has keyboard focus', filter_entry)
        xdotool('type', '--clearmodifiers', 'kept')
        wait_for('initial filter text', lambda: accessible_text(filter_entry()) == 'kept')

        def path_entry():
            return next((node for node in application_nodes(pid)
                         if node.get_name() == 'Open filesystem path'
                         and node.get_state_set().contains(Atspi.StateType.FOCUSED)), None)

        xdotool('key', '--clearmodifiers', 'ctrl+l')
        wait_for('the Files path entry receives keyboard focus', path_entry)
        current_path = accessible_text(path_entry())
        draft = '/unsubmitted-workspace-focus-fixture'
        xdotool('type', '--clearmodifiers', draft)
        wait_for('the unsubmitted path is only in the editor', lambda: accessible_text(path_entry()) == draft)
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('cancelling the path restores the same Files filter and query',
                 lambda: accessible_text(filter_entry()) == 'kept' and not showing('Open filesystem path'))
        xdotool('key', '--clearmodifiers', 'ctrl+l')
        wait_for('Ctrl+L reopens with the committed path',
                 lambda: path_entry() and accessible_text(path_entry()) == current_path)
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('repeated cancellation preserves Files focus',
                 lambda: accessible_text(filter_entry()) == 'kept')
        xdotool('type', '--clearmodifiers', 'x')
        wait_for('typing after cancellation appends at the previous caret',
                 lambda: accessible_text(filter_entry()) == 'keptx')
        xdotool('key', '--clearmodifiers', 'BackSpace')
        wait_for('filter is ready for further editing', lambda: accessible_text(filter_entry()) == 'kept')
        assert not (root / 'second.input').exists()
        print('Anvil Files restored the filter after cancelling a path and reopened with the committed path.')

        os.kill(second, signal.SIGTERM)
        wait_for('the active tab exits and its replacement maps', lambda: screen('first') and not screen('second'))

        receipt = root / 'first.input'
        xdotool('type', '--clearmodifiers', ' suffix')
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('filter refinement or wrong PTY input',
                 lambda: accessible_text(filter_entry()) == 'kept suffix' or receipt.exists())
        assert not receipt.exists(), receipt.read_bytes()

        xdotool('key', '--clearmodifiers', 'Escape')
        terminal = wait_for('surviving terminal', lambda: screen('first'))
        bounds = terminal.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        xdotool('mousemove', '--window', window, str(bounds.x + bounds.width // 2),
                str(bounds.y + bounds.height // 2), 'click', '1')
        wait_for('deliberate terminal focus', lambda: screen('first', Atspi.StateType.FOCUSED))
        xdotool('type', '--clearmodifiers', 'intentional-input')
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('surviving PTY receives deliberate input',
                 lambda: receipt.is_file() and receipt.read_bytes() == b'intentional-input')
        assert Path(f'/proc/{first}/fd/0').readlink() == tty
        print(f'Anvil {mode} active tab exit preserved Files editing and the surviving PTY.')

        xdotool('windowsize', '--sync', window, '390', '690')
        xdotool('key', '--clearmodifiers', 'F8')
        wait_for('Agent Tasks hides the surviving terminal', lambda: not screen('first'))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+h')
        wait_for('retained command in History', lambda: showing(recalled))
        xdotool('key', '--clearmodifiers', 'Escape')
        wait_for('cancelling History keeps Agent Tasks visible',
                 lambda: not showing(recalled) and not screen('first'))
        xdotool('key', '--clearmodifiers', 'ctrl+shift+h')
        wait_for('focused History editor and retained commands after reopening',
                 lambda: palette_entry('Search history') and visible_commands() == commands)
        # History accepts the implicit prefix. The second success differs only by case.
        xdotool('type', '--clearmodifiers', 'cwd:/retry rvw')
        wait_for('History searches the latest saved folder without an explicit prefix',
                 lambda: visible_commands() == {successful})
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', 'exit:0 cwd:tests =Review-marker')
        wait_for('History supports both filters without the palette prefix',
                 lambda: visible_commands() == {other_case})
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', 'exit:0 =review-marker')
        wait_for('exit 0 and literal text find the successful retry',
                 lambda: visible_commands() == {successful})
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', '@!review')
        wait_for('only the failed command survives filtering',
                 lambda: visible_commands() == {recalled})
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', '@!=Review-marker')
        wait_for('literal failed history is case sensitive',
                 lambda: not showing(recalled)
                 and showing('No failed commands in saved history contain this exact text'))
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', '@!=review-marker')
        wait_for('the exact text matches only a saved failure',
                 lambda: visible_commands() == {recalled})
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('history recall reveals and focuses the original terminal',
                 lambda: screen('first', Atspi.StateType.FOCUSED) and not showing(recalled))
        recalled_receipt = root / 'first.history-input'
        assert not recalled_receipt.exists()
        xdotool('type', '--clearmodifiers', ' for review')
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('the recalled text is editable and submits only on a deliberate second Enter',
                 lambda: recalled_receipt.is_file() and recalled_receipt.read_text() == recalled + ' for review')
        assert Path(f'/proc/{first}/fd/0').readlink() == tty
        print('Anvil History filtered saved failures and recalled the command into the original PTY for review.')

        xdotool('key', '--clearmodifiers', 'F8')
        wait_for('Agent Tasks takes ownership again', lambda: not screen('first'))
        clipboard('hidden clipboard marker ')
        xdotool('key', '--clearmodifiers', 'ctrl+shift+v')
        time.sleep(.35)
        assert not screen('first')
        xdotool('key', '--clearmodifiers', 'ctrl+1')
        wait_for('deliberately returning to the terminal restores its keyboard focus',
                 lambda: screen('first', Atspi.StateType.FOCUSED))
        visible_clipboard = '可见 Ω'
        clipboard(visible_clipboard)
        xdotool('key', '--clearmodifiers', 'ctrl+shift+v')
        wait_for('visible terminal echoes the deliberate paste',
                 lambda: visible_clipboard in accessible_text(screen('first', Atspi.StateType.FOCUSED)))
        xdotool('key', '--clearmodifiers', 'Return')
        clipboard_receipt = root / 'first.clipboard-input'
        wait_for('the PTY submits its edited line', clipboard_receipt.is_file)
        assert clipboard_receipt.read_text() == visible_clipboard, clipboard_receipt.read_text()
        assert Path(f'/proc/{first}/fd/0').readlink() == tty
        print('Anvil clipboard shortcuts left the hidden terminal untouched and pasted after it was revealed.')

        xdotool('key', '--clearmodifiers', 'ctrl+shift+l')
        wait_for('Filter Tabs opens the compact drawer and focuses its entry',
                 lambda: showing('Close sidebar drawer') and tab_filter())
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('an empty query leaves the filter focused even with one tab', tab_filter)
        xdotool('type', '--clearmodifiers', 'missing-workspace-tab')
        wait_for('the filter hides nonmatching rows while typing stays in its editor',
                 lambda: accessible_text(tab_filter()) == 'missing-workspace-tab'
                 and not showing('workspace-tab-first', Atspi.Role.TOGGLE_BUTTON))
        xdotool('key', '--clearmodifiers', 'KP_Enter')
        wait_for('an unmatched query leaves the filter focused', tab_filter)
        xdotool('key', '--clearmodifiers', 'ctrl+a')
        xdotool('type', '--clearmodifiers', 'WORKSPACE-TAB-FIRST')
        wait_for('the case-insensitive query reveals the matching tab',
                 lambda: showing('workspace-tab-first', Atspi.Role.TOGGLE_BUTTON) and tab_filter())
        xdotool('key', '--clearmodifiers', 'Return')
        wait_for('confirming the already-active tab refocuses its terminal',
                 lambda: not showing('Close sidebar drawer') and screen('first', Atspi.StateType.FOCUSED))
        print('Anvil Filter Tabs reveals its editor in compact navigation and filters the live tab list.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--mode', choices=('unified', 'vte'), default='unified')
    args = parser.parse_args()
    start_accessibility()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix='anvil-workspace-focus-') as directory:
        run(binary, Path(directory), args.mode)
    for mode in ('block', 'chat'):
        with tempfile.TemporaryDirectory(prefix=f'anvil-{mode}-selection-') as directory:
            run_card_selection(binary, Path(directory), mode)
