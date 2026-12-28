#!/usr/bin/env python3
"""Run actual AppModel pane transitions against deterministic widget boundaries.

No GTK/PTY or model services are launched. Rust methods are extracted unchanged
from workspace_ops.rs, navigation_ui.rs, task_ops.rs, agent_workspace_ui.rs
and action_ops.rs. The geometry selector comes from the locked core dependency.
External controllers and tree operations are stubbed, including process
retention and central-surface widgets.
"""
from pathlib import Path
import json
import os
import re
import subprocess
import tempfile
import textwrap
ROOT = Path(__file__).resolve().parents[1]

def item(source, marker):
    assert source.count(marker) == 1, marker
    start = source.index(marker)
    line = source.rfind('\n', 0, start) + 1
    indent = source[line:start]
    opening = source.index('{', start)
    close = re.search(r'^' + re.escape(indent) + r'}[ \t]*$', source[opening:], re.M)
    assert close, marker
    return textwrap.dedent(source[line:opening + close.end()])

def main():
    source = Path(os.environ.get('WORKSPACE_SEARCH_SOURCE', ROOT / 'src/workspace_ops.rs')).read_text().split('#[cfg(test)]')[0]
    fixture = (ROOT / 'scripts/workspace_search_transition_harness.rs').read_text()
    metadata = json.loads(subprocess.run(
        [os.environ.get('CARGO', 'cargo'), 'metadata', '--locked', '--format-version=1'],
        cwd=ROOT, check=True, text=True, stdout=subprocess.PIPE,
    ).stdout)
    core = next(package for package in metadata['packages'] if package['name'] == 'jterm_core')
    pane_layout = Path(core['manifest_path']).parent / 'src/pane_layout.rs'
    for module, path in [('tab_scope', 'vendor/tab_scope.rs'), ('tab_navigation', 'src/tab_navigation.rs')]:
        fixture = fixture.replace(f'// @{module}',
            '#[path = ' + json.dumps(str(ROOT / path), ensure_ascii=False) + f']\nmod {module};')
    fixture = fixture.replace('// @pane_layout',
        '#[path = ' + json.dumps(str(pane_layout), ensure_ascii=False) + ']\nmod pane_layout;\n'
        'use pane_layout::{directional_focus_target, PaneDirection as Direction, PaneRect, Rect as PaneBounds};')
    methods = ['pub(crate) fn cycle_pane_focus(', 'pub(crate) fn focus_pane_directional(', 'pub(crate) fn close_pane(',
               'pub(crate) fn rollback_failed_split(', 'pub(crate) fn find_pane(',
               'pub(crate) fn insert_tab_after_active(', 'fn insert_unpinned_tab(',
               'fn forget_removed_tab(', 'pub(crate) fn finish_tab_drag(',
               'pub(crate) fn switch_to_last_used_tab(', 'pub(crate) fn switch_tab(', 'pub(crate) fn reorder_tab(',
               'fn detach_pane_from_tab(', 'pub(crate) fn close_tab(', 'pub(crate) fn close_tabs(', 'pub(crate) fn select_tab(']
    for marker in ['fn begin_search_pane_transition(', 'fn finish_search_pane_transition(', 'fn select_tab_from_pane(',
                   'fn should_restore_pane_focus(', 'pub(crate) fn cycle_visible_pane_focus(']:
        if marker in source:
            methods.append(marker)
    # Split creates a real terminal controller, unavailable in this fixture.
    # Guard the production commit closure's before/after ordering separately.
    split = item(source, 'pub(crate) fn split_active(')
    if 'begin_search_pane_transition' in split:
        assert split.index('begin_search_pane_transition') < split.index('slot.replace_with_split')
        assert split.index('tab.active_pane =') < split.index('finish_search_pane_transition')
        assert split.index('finish_search_pane_transition') < split.index('.emit(VteInput::GrabFocus)')
    # The producer of a duplicate is a new local shell. The launch arguments
    # must follow the selected leaf without replaying its foreground command.
    duplicate = item(source, 'pub(crate) fn duplicate_active_tab(')
    assert 'src.panes.get(src.active_pane)' in duplicate
    assert 'let mode = source.terminal.mode()' in duplicate
    assert 'let cwd = source.working_directory_for_launch()' in duplicate
    assert re.search(r'mode,\s*InitialCommands::default\(\),\s*cwd,', duplicate)
    navigation = (ROOT / 'src/navigation_ui.rs').read_text()
    task_ops = (ROOT / 'src/task_ops.rs').read_text()
    workspace_ui = (ROOT / 'src/agent_workspace_ui.rs').read_text()
    actions = (ROOT / 'src/action_ops.rs').read_text()
    extracted = '\n'.join(item(source, marker) for marker in methods)
    for method in ('rebuild_tab_strip', 'sync_tab_strip', 'refresh_tab_filter_after_panes_changed'):
        extracted += '\n' + item(navigation, f'pub(crate) fn {method}(')
    extracted += '\n' + item(task_ops, 'pub(crate) fn release_task_terminal(')
    extracted += '\n' + item(task_ops, 'pub(crate) fn note_task_terminals_closed(')
    extracted += '\n' + item(workspace_ui, 'pub(crate) fn show_terminal_workspace(')
    extracted += '\n' + item(actions, 'pub(crate) fn toggle_search(')
    fixture = fixture.replace('// @methods', extracted)
    helpers = ['fn switch_tab_empty_notice(', 'fn pinned_reorder_destination(',
               'fn active_index_after_remove(', 'fn replacement_pane(', 'fn tab_selection_after_close(']
    fixture = fixture.replace('// @index', '\n'.join(item(source, marker) for marker in helpers))
    fixture = fixture.replace('// @focus_tree', item((ROOT / 'src/main.rs').read_text(), 'fn widget_is_within('))
    fixture = fixture.replace('// @changed', item((ROOT / 'src/search.rs').read_text(), 'pub(crate) fn active_pane_changed('))
    with tempfile.TemporaryDirectory(prefix='workspace-search-') as d:
        rs = Path(d) / 'test.rs'; rs.write_text(fixture)
        binary = Path(d) / 'test'
        cfg = ['--cfg', 'visible_pane_cycle'] if 'pub(crate) fn cycle_visible_pane_focus(' in source else []
        subprocess.run([os.environ.get('RUSTC', 'rustc'), '--edition=2021', '--test', *cfg, str(rs), '-o', str(binary)], check=True)
        subprocess.run([str(binary), '--test-threads=1'], check=True)

if __name__ == '__main__':
    main()
