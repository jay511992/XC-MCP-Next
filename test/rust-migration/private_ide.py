"""Exercise an acceptance DLL on an owned Windows desktop and disposable project."""
import argparse
import ctypes as C
from ctypes import wintypes as W
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'test'))
sys.path.insert(0, str(Path(__file__).resolve().parent))
from pane_capture import capture
from test_single_dll import build, projects, PrivateDesktop, instances
from cli_anything.xcide.utils.win_debug import DebugProcess

TARGET = ROOT / 'rust/target/ide-acceptance'
DLL = TARGET / 'x86_64-pc-windows-msvc/release/plug_xcmcp.dll'


def observe_plugin(process, plugin, report):
    # Observe debug events before DebugProcess closes the loader's file handle.
    wait = process.api.WaitForDebugEventEx
    filename = process.api.GetFinalPathNameByHandleW
    filename.argtypes = [W.HANDLE, W.LPWSTR, W.DWORD, W.DWORD]
    filename.restype = W.DWORD
    base = None

    def observe(pointer, timeout):
        nonlocal base
        ready = wait(pointer, timeout)
        if ready:
            event = pointer._obj
            if event.code == 6 and event.data.handle:
                path = C.create_unicode_buffer(32768)
                if filename(event.data.handle, path, len(path), 0):
                    if Path(path.value.removeprefix('\\\\?\\')) == plugin:
                        base = event.data.create.process  # second pointer in LOAD_DLL_DEBUG_INFO
                        report['load_thread'] = event.tid
            if event.code == 7 and base and event.data.handle == base:
                report['unload_thread'] = event.tid
                base = None
        return ready

    process.api.WaitForDebugEventEx = observe


def exercise(target, project, temporary, report, *, dialog_context=None):
    def rpc(method, **params):
        result = json.loads(target.post(dict(jsonrpc='2.0', id=1, method=method, params=params),
                                        timeout=5 if dialog_context else 145))
        if 'result' not in result:
            raise RuntimeError(str(result)[:500])
        return result['result']

    def call(tool, /, **arguments):
        result = rpc('tools/call', name=tool, arguments=arguments)
        value = json.loads(result['content'][0]['text'])
        if result.get('isError') or value.get('ok') is False:
            raise RuntimeError(f'{tool} failed: {str(value)[:1400]}')
        report.setdefault('calls', []).append(tool)
        return value

    tools = rpc('tools/list')['tools']
    assert len(tools) == len({tool['name'] for tool in tools}) == 92
    status = call('xc_status')
    report['pane'] = {k: v for k, v in status.items() if k.startswith('mcpLog')}
    print('Initial pane', report['pane'], flush=True)
    assert status['pid'] == report['pid'] and status['workspaceBackend'] == 'native Rust'
    assert status['mcpLogPane'] and status['mcpLogVisible']
    assert Path(call('xc_get_project')['project_file']) == project
    assert 'parsing' in call('xc_parse_status')
    dialogs = call('xc_get_dialogs')
    assert dialogs['ok'] and dialogs['complete'] and not dialogs['truncated'], dialogs
    assert dialogs['pid'] == report['pid'] and dialogs['count'] == 0, dialogs
    assert dialogs['dialogs'] == [] and dialogs['errors'] == [], dialogs
    if dialog_context:
        from dialog_checks import exercise_dialogs
        report['initial_dialogs'] = dialogs
        exercise_dialogs(call, report=report, **dialog_context)
        status = call('xc_status')
        assert status['mcpLogPane'] and status['mcpLogVisible'], status
        report['pane'] = {k: v for k, v in status.items() if k.startswith('mcpLog')}
        return
    assert '入口函数_窗口' in call('xc_editor_get')['text']
    assert call('xc_list_functions', filter='入口函数')['count'] > 0
    assert call('xc_symbol', name='入口函数_窗口')['lineno'] == 1
    assert call('xc_goto_function', name='入口函数_窗口')['moved']
    assert call('xc_server', action='status')['running']
    assert Path(call('xcide_project_sources_list')['project_file']) == project
    assert call('xcide_session_status')['project'] is None
    assert call('xcide_session_history')['entries'] == []
    created = call('xcide_project_new', directory=str(temporary), name='RunExit', configuration='调试版', platform='x64')
    selected = created['project_file']
    assert Path(selected).is_file() and Path(selected).is_relative_to(temporary)
    assert Path(call('xcide_session_status')['project']) == Path(selected)
    assert call('xcide_session_history')['entries'] == [dict(current=True, project=selected)]
    directory = str(temporary / 'session')
    started = call('xcide_ide_start', directory=directory, timeout=60, idle_timeout=120)
    report['child'] = started['pid']
    print('Private IDE ready', report['child'], flush=True)
    try:
        assert started['status'] == 'running'
        listed = call('xcide_ide_list', root=str(temporary))
        assert [entry['pid'] for entry in listed['instances']] == [started['pid']]
        assert Path(call('xcide_ide_call', instance=directory, tool='xc_get_project')['project_file']) == Path(selected)
    finally:
        assert call('xcide_ide_stop', instance=directory)['status'] == 'stopped'
    result = call('xcide_build', diagnostics=True, timeout=90)
    assert result['compiler']['compiled'] and result['compiler']['errorCount'] == 0
    exe = Path(result['exe']['path'])
    assert exe.is_relative_to(temporary) and exe.is_file() and result['exe']['architecture'] == 'AMD64'
    report['build'] = dict(architecture='AMD64', errors=0, bytes=exe.stat().st_size)
    run = call('xcide_runtime_run', exe=str(exe), output=str(temporary / 'run'), timeout=15)
    assert run['exit_code'] == 0 and not run['terminated']
    print('Build and runtime passed', report['build'], flush=True)

    # Match the existing C++ diagnostic contract without leaving the fixture
    # project in a broken state for the final visual capture.
    original_source = call('xc_editor_get')['text']
    broken = temporary / 'broken.xc'
    broken.write_text(
        '函数 整型 入口函数_窗口()\n\t不存在的函数()\n\t返回 0\n', encoding='utf-8'
    )
    call('xcide_editor_write', path='main.xc', input_file=str(broken))
    failure = rpc('tools/call', name='xcide_build', arguments={'diagnostics': True, 'timeout': 90})
    assert failure.get('isError'), failure
    errors = json.loads(failure['content'][0]['text'])
    assert errors['compiler']['errorCount'] > 0 and errors['exe'] is None, errors
    assert any(
        item.get('line') == 2 and '不存在的函数' in item['message']
        for item in errors['diagnostics']
    ), errors
    report['failed_build'] = {
        'errorCount': errors['compiler']['errorCount'],
        'diagnostic': next(
            item for item in errors['diagnostics']
            if item.get('line') == 2 and '不存在的函数' in item['message']
        ),
    }
    print('Compiler failure diagnostics passed', flush=True)
    original = temporary / 'original.xc'
    original.write_text(original_source, encoding='utf-8')
    call('xcide_editor_write', path='main.xc', input_file=str(original))

    for _ in range(1001):
        rpc('ping')
    end = time.monotonic() + 10
    while True:
        status = call('xc_status')
        report['trim'] = {k: v for k, v in status.items() if k.startswith('mcpLog')}
        if status['mcpLogPending'] == 0 or time.monotonic() > end:
            break
        time.sleep(.1)
    assert status['mcpLogLines'] >= 2002 and status['mcpLogRows'] == 2000, report['trim']
    assert status['mcpLogDropped'] == status['mcpLogPending'] == 0
    report['pane'] = {k: v for k, v in status.items() if k.startswith('mcpLog')}


def verify(report, *, dialogs=False, output=TARGET, dll=DLL):
    with ExitStack() as stack:
        temporary = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='xcmcp-accept-')))
        project = Path(projects.create_project(temporary, 'HostNative', configuration='调试版', platform='x64')['project_file'])
        base, executable, data = build._isolated_ide(projects.resolve_ide_root(None), project)
        stack.callback(build._remove_isolated_ide, base)
        plugin = data / 'plug/plug_xcmcp.dll'
        shutil.copyfile(dll, plugin)
        if dialogs:
            plugin.with_suffix('.dialogs').write_text('xcmcp-dialog-test', encoding='utf-8')
        events = plugin.with_suffix('.events')
        desktop = PrivateDesktop()
        stack.callback(desktop.close)
        registry = temporary / 'registry'
        with patch.dict(os.environ, LOCALAPPDATA=str(base / 'user'), XC_MCP_PORT='0',
                        XC_MCP_INSTANCE_DIR=str(registry), XC_IDE_ROOT=str(base)):
            process = DebugProcess(executable, [], base, temporary, desktop.name)
        stack.callback(process.close)
        report['pid'] = process.pid
        observe_plugin(process, plugin, report)
        target = None
        window = None
        user, _ = build._windows_api()
        pool = stack.enter_context(ThreadPoolExecutor(1))

        def wait(task, timeout):
            future = pool.submit(task)
            deadline = time.monotonic() + timeout
            while not future.done():
                if process.exit_code is not None or time.monotonic() > deadline:
                    raise RuntimeError(f'IDE exit {process.exit_code} or timed out in {task}')
                process.poll(15)
            return future.result()

        try:
            deadline = time.monotonic() + 40
            while time.monotonic() < deadline and process.exit_code is None:
                process.poll(20)
                if events.exists() and 'init.failed' in events.read_text(encoding='utf-8'):
                    break
                if registry.exists() and any(registry.glob('*.json')):
                    found = wait(lambda: instances.discover(str(registry), pid=process.pid,
                                                          project=str(project), timeout=2), 4)
                    if found:
                        target = found[0]
                        break
            if target is None:
                raise RuntimeError('Private IDE readiness failed')
            # Keep pumping debug events while the UI thread answers health
            # requests. Enumerate the private desktop before using its handles.
            info = wait(lambda: target.health(timeout=3), 5)
            window = int(info['hwnd'])
            visible_windows = build._ide_windows(process.pid, executable, desktop.handle)
            if not window or window not in visible_windows or user.IsWindow(window) == 0:
                raise RuntimeError(
                    f'private IDE main window is not live: hwnd={window}, '
                    f'visible={visible_windows}'
                )
            pid = W.DWORD()
            report['ui_thread'] = user.GetWindowThreadProcessId(window, C.byref(pid))
            if not report['ui_thread'] or pid.value != process.pid:
                raise RuntimeError(
                    f'private IDE window owner mismatch: hwnd={window}, '
                    f'window_pid={pid.value}, process_pid={process.pid}, '
                    f'ui_thread={report["ui_thread"]}'
                )
            dialog_context = dict(events=events, pid=process.pid, ui_thread=report['ui_thread'],
                                  executable=executable, desktop=desktop.handle, output=output) if dialogs else None
            wait(lambda: exercise(target, project, temporary, report,
                                  dialog_context=dialog_context), 90 if dialogs else 300)
            assert window in build._ide_windows(process.pid, executable, desktop.handle)
            report['client_size'] = wait(lambda: capture(window, output / 'pane.png'), 10)
        finally:
            if target and process.exit_code is None:
                if window in build._ide_windows(process.pid, executable, desktop.handle):
                    if not user.PostMessageW(window, 0x0010, 0, 0):
                        raise C.WinError(C.get_last_error())
                    deadline = time.monotonic() + 20
                    while process.exit_code is None and time.monotonic() < deadline:
                        process.poll(25)
            report['exit_code'] = process.exit_code
            report['events'] = events.read_text(encoding='utf-8').splitlines() if events.exists() else []
            report['exceptions'] = [e for e in process.exceptions if not e['first_chance']]
        assert process.exit_code in (0, 1) and not report['exceptions']
        assert report['load_thread'] == report['unload_thread'] == report['ui_thread']
        events = [line.split() for line in report['events']]
        assert all(int(pid) == process.pid and int(tid) == report['ui_thread'] for pid, tid, _ in events)
        sequence = [event for _, _, event in events]
        assert sequence[:2] == ['init.enter', 'init.ok'] and sequence[-2:] == ['exit.enter', 'exit.ok']
        assert 'event.11' in sequence
        assert sequence.count('event.enter') == sequence.count('event.leave')
        pane = next((event.split('.') for event in sequence if event.startswith('pane.')), None)
        assert pane and pane[1:3] == ['true', 'true'], pane
        left, top, right, bottom = map(int, pane[3:7])
        assert left >= 0 and top >= 0 and right > left and bottom > top, pane
        report['pane_layout'] = dict(grouped=True, active=True, rect=[left, top, right, bottom])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--dialogs', action='store_true',
                        help='Exercise owned native and XCGUI modal dialogs instead of build/run tests.')
    args = parser.parse_args()
    output = ROOT / 'rust/target/dialog-acceptance' if args.dialogs else TARGET
    dll = output / 'x86_64-pc-windows-msvc/release/plug_xcmcp.dll'
    if not dll.is_file() or not __debug__:
        raise SystemExit(f'Build the ide-acceptance feature DLL into {output} first and run '
                         'Python with assertions enabled.')
    report = {}
    try:
        verify(report, dialogs=args.dialogs, output=output, dll=dll)
        report['passed'] = True
    finally:
        serialized = json.dumps(report, ensure_ascii=False, indent=2)
        (output / 'result.json').write_text(serialized, encoding='utf-8')
        print(serialized)
