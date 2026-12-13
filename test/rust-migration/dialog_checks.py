"""Read owned modal fixtures through the real private IDE's MCP endpoint."""

import ctypes as C
from ctypes import wintypes as W
import time

from pane_capture import capture
from test_single_dll import build


CONTROL_MESSAGE = 0x8000 + 0x4D44


def exercise_dialogs(call, events, pid, ui_thread, executable, desktop, output, report):
    # The caller keeps pumping the debuggee on its main thread while this runs
    # on the acceptance worker. Never send messages to unverified HWNDs.
    user, _ = build._windows_api()
    user.GetClientRect.argtypes = [W.HWND, C.POINTER(W.RECT)]
    user.GetClientRect.restype = W.BOOL
    user.IsWindow.argtypes = [W.HWND]
    user.IsWindow.restype = W.BOOL
    user.GetClassNameW.argtypes = [W.HWND, W.LPWSTR, C.c_int]
    user.GetClassNameW.restype = C.c_int
    user.GetAncestor.argtypes = [W.HWND, W.UINT]
    user.GetAncestor.restype = W.HWND

    def class_name(hwnd):
        value = C.create_unicode_buffer(256)
        if not user.GetClassNameW(hwnd, value, len(value)):
            raise C.WinError(C.get_last_error())
        return value.value

    def identity(hwnd):
        assert hwnd and user.IsWindow(hwnd), f'Fixture HWND is not live: {hwnd}'
        owner = W.DWORD()
        thread = user.GetWindowThreadProcessId(hwnd, C.byref(owner))
        assert owner.value == pid and thread == ui_thread, (hwnd, owner.value, thread)
        return dict(hwnd=f'0x{hwnd:X}', pid=owner.value, thread=thread,
                    className=class_name(hwnd))

    def trace():
        if not events.exists():
            return []
        # The IDE can append while the worker reads; only consume complete
        # records, never an in-progress HWND or event name.
        return [line.rstrip('\r\n') for line in events.read_text(encoding='utf-8').splitlines(keepends=True)
                if line.endswith('\n')]

    def wait_for(description, read, ready, timeout=6):
        deadline = time.monotonic() + timeout
        while True:
            value = read()
            if ready(value):
                return value
            if time.monotonic() >= deadline:
                raise AssertionError(f'Timed out waiting for {description}: {value!r}')
            time.sleep(.05)

    def control_events():
        rows = [line.split() for line in trace()]
        return [row for row in rows if len(row) == 3 and row[2].startswith('dialog.control.')]

    entries = wait_for('dialog control trace', control_events, bool)
    assert len(entries) == 1, entries
    owner, thread, event = entries[0]
    assert int(owner) == pid and int(thread) == ui_thread, entries
    number = event.removeprefix('dialog.control.')
    assert number.isdecimal(), event
    control = int(number)
    control_identity = identity(control)
    assert control_identity['className'] == 'XCMCP.Rust.LogPane', control_identity
    # Message-only windows have the system's Message ancestor, not a desktop
    # top-level slot. Check both before using this test-only control protocol.
    ancestor = user.GetAncestor(control, 1)  # GA_PARENT
    assert ancestor and class_name(ancestor) == 'Message', control_identity
    assert not user.IsWindowVisible(control), control_identity
    assert control not in build._ide_windows(pid, executable, desktop), control_identity
    evidence = report['dialogs'] = dict(
        control={**control_identity, 'message_only': True}, fixtures={})

    def post(command):
        assert identity(control) == control_identity
        if not user.PostMessageW(control, CONTROL_MESSAGE, command, 0):
            raise C.WinError(C.get_last_error())

    def empty(value):
        assert value['ok'] and value['complete'] and not value['truncated'], value
        assert value['pid'] == pid and value['count'] == 0, value
        assert value['dialogs'] == [] and value['errors'] == [], value

    def check(value, source, title, text, truncated=False, expected_hwnd=None):
        assert value['ok'] and value['errors'] == [], value
        assert value['complete'] is (not truncated) and value['truncated'] is truncated, value
        assert value['pid'] == pid and value['count'] == len(value['dialogs']) == 1, value
        row = value['dialogs'][0]
        assert row['pid'] == pid and row['readable'] and row['truncated'] is truncated, row
        assert (row['source'], row['title'], row['text']) == (source, title, text), row
        assert isinstance(row['hwnd'], str) and row['hwnd'].startswith('0x'), row
        hwnd = int(row['hwnd'], 16)
        if expected_hwnd is not None:
            assert hwnd == expected_hwnd, (hwnd, expected_hwnd)
        actual = identity(hwnd)
        assert actual['className'] == row['className'], (actual, row)
        assert row['className'] == ('#32770' if source == 'win32' else 'XCGUI'), row
        assert hwnd in build._ide_windows(pid, executable, desktop), actual
        assert user.IsWindowVisible(hwnd), actual
        return hwnd, actual

    for source, command in (('win32', 1), ('xcgui', 2)):
        title = f'XCMCP {pid} {source} 验收'
        prefix = f'{source} 第一行\n'
        text = prefix + '测' * (127 - len(prefix)) + '😀\n末行校验'
        assert len(text[:128]) == 128 and text[:128].endswith('😀')
        fixture = evidence['fixtures'][source] = {}
        close_event = f'{pid} {ui_thread} dialog.closed.{source}'
        assert close_event not in trace(), close_event
        post(command)
        try:
            full = wait_for(f'{source} dialog', lambda: call('xc_get_dialogs'),
                            lambda value: value['count'] > 0)
            fixture['full'] = full
            hwnd, actual = check(full, source, title, text)
            fixture['window'] = actual
            repeated = call('xc_get_dialogs')
            fixture['repeated'] = repeated
            check(repeated, source, title, text, expected_hwnd=hwnd)
            assert repeated == full, (full, repeated)
            shortened = call('xc_get_dialogs', maxChars=128)
            fixture['truncated'] = shortened
            check(shortened, source, title, text[:128], truncated=True, expected_hwnd=hwnd)
            shortened['dialogs'][0]['text'].encode('utf-8', 'strict')
            restored = call('xc_get_dialogs')
            fixture['full_after_truncation'] = restored
            check(restored, source, title, text, expected_hwnd=hwnd)
            assert restored == full, (full, restored)
            client = W.RECT()
            assert user.GetClientRect(hwnd, C.byref(client))
            assert client.right > 0 and client.bottom > 0, actual
            fixture['client_size'] = client.right, client.bottom
            if source == 'win32':
                assert capture(hwnd, output / 'dialog-win32.png') == fixture['client_size']
        finally:
            # Closing is routed only through the validated owned control. Do
            # not broadcast WM_CLOSE to the IDE's other popups or panes.
            post(0)
            wait_for(f'{source} modal unwind', trace, lambda lines: close_event in lines)
            fixture['closed_trace'] = close_event
        after = call('xc_get_dialogs')
        fixture['empty_after_close'] = after
        empty(after)
