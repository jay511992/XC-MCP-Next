"""Native engine edge cases through the real DLL, independent archive fixtures."""
import struct
import zlib
import ctypes
from ctypes import wintypes
import threading
from zipfile import ZipFile


class ProcessAudit:
    """Observe descendants of the tested IDE, excluding the Python test runner."""
    def __init__(self, pid):
        self.root_pid, self.records, self.errors = pid, {}, []
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def run(self):
        class Entry(ctypes.Structure):
            _fields_ = [("size", wintypes.DWORD), ("usage", wintypes.DWORD), ("pid", wintypes.DWORD),
                        ("heap", ctypes.c_size_t), ("module", wintypes.DWORD), ("threads", wintypes.DWORD),
                        ("parent", wintypes.DWORD), ("priority", wintypes.LONG), ("flags", wintypes.DWORD),
                        ("exe", wintypes.WCHAR * 260)]
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
        kernel.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
        kernel.Process32FirstW.argtypes = kernel.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(Entry)]
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
        # Retain process handles until the end so Windows cannot reuse a tracked
        # PID and make unrelated processes appear to be IDE descendants.
        handles = {}
        def times(handle):
            values = [wintypes.FILETIME() for _ in range(4)]
            if not kernel.GetProcessTimes(handle, *[ctypes.byref(v) for v in values]):
                return None
            return [v.dwHighDateTime << 32 | v.dwLowDateTime for v in values[:2]]
        while not self.stop.is_set():
            snapshot = kernel.CreateToolhelp32Snapshot(2, 0)
            if snapshot == ctypes.c_void_p(-1).value:
                self.errors.append(ctypes.get_last_error())
                break
            try:
                entries, entry = [], Entry()
                entry.size = ctypes.sizeof(entry)
                found = kernel.Process32FirstW(snapshot, ctypes.byref(entry))
                while found:
                    entries.append((entry.pid, entry.parent, entry.exe))
                    found = kernel.Process32NextW(snapshot, ctypes.byref(entry))
                for _ in range(8):
                    before = len(handles)
                    for pid, parent, exe in entries:
                        if pid in handles or (pid != self.root_pid and parent not in handles):
                            continue
                        handle = kernel.OpenProcess(0x1000, False, pid)
                        if not handle:
                            continue  # A short-lived compiler may already have exited.
                        born = times(handle)
                        parent_times = times(handles[parent]) if parent in handles else None
                        if not born or (parent_times and (born[0] < parent_times[0] or (parent_times[1] and born[0] > parent_times[1]))):
                            kernel.CloseHandle(handle)
                            continue
                        handles[pid] = handle
                        self.records[pid] = {"pid": pid, "parent": parent, "exe": exe, "created": born[0]}
                    if len(handles) == before:
                        break
            finally:
                kernel.CloseHandle(snapshot)
            self.stop.wait(.05)
        for handle in handles.values():
            kernel.CloseHandle(handle)

    def finish(self):
        self.stop.set()
        self.thread.join(3)
        forbidden = [r for r in self.records.values() if "python" in r["exe"].lower() or "pypy" in r["exe"].lower()]
        return {"status": "passed" if not forbidden and not self.errors else "failed",
                "sample_interval_ms": 50, "observed_processes": list(self.records.values()),
                "forbidden": forbidden, "errors": self.errors}


class NativeWorkspaceCases:
    async def test_native_archive_deflate_and_rejections(self):
        async with self.client() as client:
            await self.call(client, "project_open", project_file=str(self.project))
            raw = ("中文压缩资源 & abcdefghijklmnop\n" * 600).encode()
            for label, level, strategy in (("stored", 0, 0), ("fixed", 6, zlib.Z_FIXED), ("dynamic", 6, 0)):
                compressor = zlib.compressobj(level, zlib.DEFLATED, -15, strategy=strategy)
                packed = compressor.compress(raw) + compressor.flush()
                self.assertEqual((packed[0] >> 1) & 3, {"stored": 0, "fixed": 1, "dynamic": 2}[label])
                name = b"data.txt"
                crc = zlib.crc32(raw)
                local = struct.pack("<I5H3I2H", 0x04034b50, 20, 0, 8, 0, 0, crc, len(packed), len(raw), len(name), 0) + name + packed
                central = struct.pack("<I6H3I5H2I", 0x02014b50, 20, 20, 0, 8, 0, 0, crc, len(packed), len(raw), len(name), 0, 0, 0, 0, 0, 0) + name
                archive = local + central + struct.pack("<I4H2IH", 0x06054b50, 0, 0, 1, 1, len(central), len(local), 0)
                file = self.project.parent / (label + ".zip")
                file.write_bytes(archive)
                read = await self.call(client, "archive_read", path=file.name, member="data.txt")
                self.assertEqual(read["content"], raw.decode())
                self.assertTrue(read["source"]["crc_verified"])
                broken = bytearray(archive)
                broken[len(local) + 16] ^= 1
                file.write_bytes(broken)
                failure = await client.call_tool("xcide_archive_read", {"path": file.name, "member": "data.txt"})
                self.assertTrue(failure.isError)
                file.write_bytes(archive[:-8])
                failure = await client.call_tool("xcide_archive_list", {"path": file.name})
                self.assertTrue(failure.isError)
            file = self.project.parent / "unsafe.zip"
            with ZipFile(file, "w") as bundle:
                for name in ("../escape.txt", "CON.txt", "duplicate.txt", "DUPLICATE.txt"):
                    bundle.writestr(name, "not exportable")
            listed = await self.call(client, "archive_list", path=file.name)
            self.assertTrue(all(not item["readable"] for item in listed["items"]))
            for item in listed["items"]:
                failure = await client.call_tool("xcide_archive_export", {"path": file.name, "member": item["id"], "output": str(self.root / "escaped.txt")})
                self.assertTrue(failure.isError)
            self.assertFalse((self.root / "escaped.txt").exists())

    async def test_native_encodings_and_xml_dtd(self):
        async with self.client() as client:
            await self.call(client, "project_open", project_file=str(self.project))
            source = self.root / "input.txt"
            source.write_text("中文修改\n第二行\n", encoding="utf-8")
            for encoding, bom in (("utf-8", b"\xef\xbb\xbf"), ("utf-16-le", b"\xff\xfe"), ("utf-16-be", b"\xfe\xff"), ("gb18030", b"")):
                target = self.project.parent / (encoding + ".xh")
                target.write_bytes(bom + "中文旧内容\r\n".encode(encoding))
                await self.call(client, "editor_write", path=str(target), input_file=str(source))
                self.assertEqual(target.read_bytes(), bom + "中文修改\r\n第二行\r\n".encode(encoding))
            target = self.project.parent / "entity.xml"
            target.write_text('<!DOCTYPE x [<!ENTITY secret SYSTEM "file:///C:/Windows/win.ini">]><windowUI>&secret;</windowUI>', encoding="utf-8")
            failure = await client.call_tool("xcide_interface_nodes", {"path": target.name})
            self.assertTrue(failure.isError)
