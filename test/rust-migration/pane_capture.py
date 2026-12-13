"""Capture the verified private IDE client without reading desktop pixels."""

import ctypes as C
from ctypes import wintypes as W
from contextlib import ExitStack
from pathlib import Path

from PIL import Image


class _BitmapHeader(C.Structure):
    _fields_ = [
        ('size', W.DWORD), ('width', W.LONG), ('height', W.LONG),
        ('planes', W.WORD), ('bit_count', W.WORD), ('compression', W.DWORD),
        ('image_size', W.DWORD), ('x_ppm', W.LONG), ('y_ppm', W.LONG),
        ('colors_used', W.DWORD), ('colors_important', W.DWORD),
    ]


def _function(lib, name, result, *arguments):
    fn = getattr(lib, name)
    fn.argtypes = arguments
    fn.restype = result
    return fn


_user = C.WinDLL('user32', use_last_error=True)
_gdi = C.WinDLL('gdi32', use_last_error=True)
_client_rect = _function(_user, 'GetClientRect', W.BOOL, W.HWND, C.POINTER(W.RECT))
_print = _function(_user, 'PrintWindow', W.BOOL, W.HWND, W.HDC, W.UINT)
_create_dc = _function(_gdi, 'CreateCompatibleDC', W.HDC, W.HDC)
_create_bitmap = _function(_gdi, 'CreateDIBSection', W.HBITMAP, W.HDC,
                           C.POINTER(_BitmapHeader), W.UINT, C.POINTER(C.c_void_p),
                           W.HANDLE, W.DWORD)
_select = _function(_gdi, 'SelectObject', W.HGDIOBJ, W.HDC, W.HGDIOBJ)
_flush = _function(_gdi, 'GdiFlush', W.BOOL)
_delete_object = _function(_gdi, 'DeleteObject', W.BOOL, W.HGDIOBJ)
_delete_dc = _function(_gdi, 'DeleteDC', W.BOOL, W.HDC)


def capture(window: int, output: Path) -> tuple[int, int]:
    """Write a nonblank client PNG and return (width, height). The caller verifies HWND ownership."""
    rect = W.RECT()
    if not window or not _client_rect(window, C.byref(rect)):
        raise RuntimeError(f'Cannot read the private IDE client rectangle for HWND {window}')
    width, height = rect.right, rect.bottom
    if width <= 0 or height <= 0:
        raise RuntimeError(f'Empty private IDE client rectangle: {width}x{height}')

    with ExitStack() as cleanup:
        dc = _create_dc(None)
        if not dc:
            raise C.WinError(C.get_last_error())
        cleanup.callback(_delete_dc, dc)
        # A negative height requests top-down, uncompressed BGRX pixels.
        header = _BitmapHeader(C.sizeof(_BitmapHeader), width, -height, 1, 32)
        bits = C.c_void_p()
        bitmap = _create_bitmap(dc, C.byref(header), 0, C.byref(bits), None, 0)
        if not bitmap:
            raise C.WinError(C.get_last_error())
        cleanup.callback(_delete_object, bitmap)
        old = _select(dc, bitmap)
        if not old:
            raise C.WinError(C.get_last_error())
        cleanup.callback(_select, dc, old)
        # PW_CLIENTONLY | PW_RENDERFULLCONTENT excludes the system title bar,
        # which could otherwise hide a blank client in the check below.
        if not _print(window, dc, 0x03) or not _flush():
            raise RuntimeError(f'Failed to render private IDE client for HWND {window}')
        image = Image.frombytes('RGB', (width, height), C.string_at(bits, width * height * 4),
                                'raw', 'BGRX')
    if all(low == high for low, high in image.getextrema()):
        raise RuntimeError(f'Blank private IDE capture for HWND {window}')
    image.save(output, format='PNG')
    return image.size
