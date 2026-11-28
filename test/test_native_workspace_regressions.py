"""Native workspace dispatch against temporary projects, without starting an IDE."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from zipfile import ZIP_DEFLATED, ZipFile


ROOT = Path(__file__).resolve().parents[1]
SCRATCH = ROOT / "out" / "review-fixes-workspace"
LIMIT = 32 * 1024 * 1024


def build_host(output):
    install = Path(os.environ.get("XC_IDE_ROOT", ROOT.parents[1])).resolve()
    vc = install / "data/VC/VC2022/14.41.34120"
    sdk = install / "data/VC/Windows Kits/10"
    exe = output / "workspace_host.exe"
    command = [str(vc / "bin/Hostx64/x64/cl.exe"), "/nologo", "/std:c++17", "/EHa", "/utf-8", "/W3", "/O2", "/MT", "/X"]
    includes = [ROOT / "src", vc / "include", *(sdk / "Include/10.0.19041.0" / part for part in ("ucrt", "um", "shared"))]
    command.extend("/I" + str(folder) for folder in includes)
    sources = ("json", "workspace", "workspace_files", "workspace_project", "workspace_library", "workspace_assets")
    command.extend(str(ROOT / "src" / (source + ".cpp")) for source in sources)
    command.extend([str(ROOT / "test/native_workspace_regression_host.cpp"), "/Fe:" + str(exe), "/link"])
    libraries = [vc / "lib/x64", *(sdk / "Lib/10.0.19041.0" / part / "x64" for part in ("ucrt", "um"))]
    command.extend("/LIBPATH:" + str(folder) for folder in libraries)
    command.extend(["kernel32.lib", "bcrypt.lib", "xmllite.lib", "shlwapi.lib", "ole32.lib"])
    subprocess.run(command, cwd=output, env=dict(os.environ, TMP=str(output), TEMP=str(output)), check=True, timeout=180)
    return exe


@unittest.skipUnless(os.name == "nt", "Windows native workspace")
class NativeWorkspaceRegressions(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        SCRATCH.mkdir(parents=True, exist_ok=True)
        build = tempfile.TemporaryDirectory(dir=SCRATCH)
        cls.addClassCleanup(build.cleanup)
        cls.exe = build_host(Path(build.name))

    def setUp(self):
        case = tempfile.TemporaryDirectory(dir=SCRATCH)
        self.addCleanup(case.cleanup)
        self.root = Path(case.name)
        self.ide = self.root / "测试 IDE"
        self.ide.mkdir()
        (self.ide / "炫彩IDE.exe").touch()
        self.first = self.project("First")
        self.second = self.project("Second")
        self.host = subprocess.Popen([self.exe], cwd=self.root, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     text=True, encoding="utf-8")
        self.addCleanup(self.close_host)

    def close_host(self):
        self.host.stdin.close()
        try:
            self.host.wait(timeout=5)
        finally:
            if self.host.poll() is None:
                self.host.kill()
                self.host.wait()
            self.host.stdout.close()

    def project(self, name, content="", folder=None):
        directory = self.root / name if folder is None else folder
        directory.mkdir(parents=True, exist_ok=True)
        file = directory / (name + ".xcproj")
        file.write_text(f'<project name="{name}">{content}</project>', encoding="utf-8")
        return file

    def call(self, tool, *, ok=True, session="case", current=None, **args):
        args = dict(workspace_session=session, workspace_ide=str(self.ide), **args)
        request = {"tool": tool, "args": args, "current": str(current or "")}
        self.host.stdin.write(json.dumps(request) + "\n")
        self.host.stdin.flush()
        response = json.loads(self.host.stdout.readline())
        self.assertEqual(response["isError"], not ok, (tool, response))
        self.assertEqual(response["result"]["ok"], ok, (tool, response))
        return response["result"]

    def test_temporary_context_and_default_fallback(self):
        self.call("project_open", project_file=str(self.first))
        result = self.call("project_sources_list", workspace_project=str(self.second))
        self.assertEqual(Path(result["project_file"]), self.second)
        self.call("project_debug_watch_add", target_project=str(self.second), expression="only_in_second")
        self.assertEqual(self.call("project_debug_list")["watches"], [])
        self.assertEqual(self.call("project_debug_list", workspace_project=str(self.second))["watches"][0]["name"], "only_in_second")
        self.call("project_open", project_file=str(self.second), dry_run=True)
        self.assertEqual(self.call("session_history")["entries"], [{"project": str(self.first), "current": True}])
        for current in (self.first, self.second):
            result = self.call("project_sources_list", current=current, session="default")
            self.assertEqual(Path(result["project_file"]), current)
        self.assertIsNone(self.call("session_status", session="default")["project"])
        self.assertEqual(self.call("session_history", session="default")["entries"], [])
        self.call("project_sources_list", current=self.first, session="unused", ok=False)

    def test_history_validates_destination_without_changing_failed_selection(self):
        self.call("project_open", project_file=str(self.first))
        self.call("project_open", project_file=str(self.second))
        history = self.call("session_history")
        first_bytes = self.first.read_bytes()
        self.first.write_bytes(b"<project>")
        self.call("session_undo", ok=False)
        self.assertEqual(self.call("session_history"), history)
        self.first.write_bytes(first_bytes)
        moved = self.second.with_suffix(".moved")
        self.second.rename(moved)
        ide_exe = self.ide / "炫彩IDE.exe"
        ide_exe.unlink()
        self.assertEqual(self.call("session_history"), history)
        self.assertEqual(self.call("session_status")["project"], str(self.second))
        self.call("session_undo", dry_run=True)
        self.assertEqual(self.call("session_history"), history)
        self.assertEqual(self.call("session_undo")["project"], str(self.first))
        undone = self.call("session_history")
        self.call("session_redo", ok=False)
        self.assertEqual(self.call("session_history"), undone)
        moved.rename(self.second)
        self.assertEqual(self.call("session_redo")["project"], str(self.second))
        ide_exe.touch()
        self.second.write_text("broken", encoding="utf-8")
        self.call("project_sources_list", ok=False)
        third = self.project("Third")
        self.call("project_open", project_file=str(third))
        self.assertEqual(self.call("session_status")["project"], str(third))

    def test_create_and_copy_select_only_committed_projects(self):
        self.call("project_open", project_file=str(self.first))
        template = self.ide / "data/template/项目模板/炫语言/demo"
        self.project("template", '<vc config="Debug" platform="x64"><setting><config name="Debug"><x64/></config></setting></vc>', template)
        self.project("example", folder=self.ide / "data/示例/demo")
        for op, name, source in [("project_new", "New", {"template_id": "demo/template"}),
                                 ("example_copy", "Copy", {"example_id": "demo/example.xcproj"})]:
            before = self.call("session_history")
            args = dict(directory=str(self.root), name=name, workspace_project=str(self.second), **source)
            self.call(op, dry_run=True, **args)
            self.assertFalse((self.root / name).exists())
            self.assertEqual(self.call("session_history"), before)
            created = self.call(op, **args)["project_file"]
            self.assertTrue(Path(created).is_file())
            if op == "project_new":
                self.assertTrue(Path(created).read_bytes().startswith(b"<?xml"))
            self.assertEqual(self.call("session_status")["project"], created)
        self.assertEqual(self.call("session_status")["cursor"], 3)

    def test_project_xml_rejected_before_replacing_original(self):
        self.call("project_open", project_file=str(self.first))
        valid = 'value["<&>"]\t变量'
        self.call("project_debug_watch_add", expression=valid)
        original = self.first.read_bytes()
        for control in ("\b", "\f", "\0", "\u0001", "\ufffe"):
            for dry in (True, False):
                with self.subTest(control=repr(control), dry=dry):
                    self.call("project_debug_watch_add", expression="bad" + control, dry_run=dry, ok=False)
                    self.assertEqual(self.first.read_bytes(), original)
        module = self.ide / "data/XC-Module/module_ok.h"
        module.parent.mkdir(parents=True)
        module.touch()
        self.call("module_add", module_file=module.name, module_name="bad\falias", ok=False)
        self.assertEqual(self.first.read_bytes(), original)
        self.assertEqual(self.call("project_debug_list")["watches"][0]["name"], valid)

    def test_editor_checks_encoded_size_before_write(self):
        self.call("project_open", project_file=str(self.first))
        target = self.first.with_suffix(".txt")
        original = "原文件".encode("utf-16")
        target.write_bytes(original)
        source = self.first.parent / "input.txt"
        source.write_bytes(b"a" * (17 * 1024 * 1024))
        for dry in (True, False):
            result = self.call("editor_write", path=target.name, input_file=source.name, dry_run=dry, ok=False)
            self.assertIn("size limit", result["error"])
            self.assertEqual(target.read_bytes(), original)
        source.write_bytes(b"b" * (LIMIT // 2 - 1))
        result = self.call("editor_write", path=target.name, input_file=source.name)
        self.assertTrue(result["verified"])
        self.assertEqual(target.stat().st_size, LIMIT)

    def test_interface_archives_utf16_and_module_references(self):
        folder = self.first.parent
        self.project("First", '<modules><item path="MODULE_OK.h"/></modules>')
        module = self.ide / "data/XC-Module-dev/sample/module_ok.h"
        module.parent.mkdir(parents=True)
        module.write_text("//@模块名称 示例", encoding="utf-8-sig")
        broken_module = self.ide / "data/XC-Module/broken/module_broken.h"
        broken_module.parent.mkdir(parents=True)
        broken_module.write_bytes(b"\xff\xfe\x00")
        self.call("project_open", project_file=str(self.first))
        layout = '<head/><windowUI><buttonUI font="@标题"/></windowUI>'
        manifest = '<manifest><header/><windowUI type="metadata"/></manifest>'
        (folder / "le.xml").write_bytes(layout.encode("utf-16"))
        (folder / "be.xml").write_bytes(b"\xfe\xff" + layout.encode("utf-16-be"))
        (folder / "regular.xml").write_text(manifest, encoding="utf-8")
        (folder / "legacy.xml").write_bytes(manifest.encode("utf-32"))
        (folder / "unrelated.zip").write_bytes(b"not a UI archive")
        archive = folder / "Ui_Zip.ZIP"
        with ZipFile(archive, "w", compression=ZIP_DEFLATED) as bundle:
            bundle.writestr("布局/main.xml", layout.encode("utf-16"))
            bundle.writestr("manifest.xml", manifest)
            bundle.writestr("legacy.xml", manifest.encode("utf-32"))
            bundle.writestr("res/resource.res", '<resources><font name="标题"/></resources>')
        for op in ("interface_list", "interface_check", "project_doctor"):
            result = self.call(op)
            self.assertEqual(result["diagnostics"], [])
            self.assertEqual((result["layoutCount"], result["uiZipCount"], result["validUiZipCount"]), (2, 1, 1))
            self.assertEqual(result["uiArchives"][0]["layoutMembers"], ["布局/main.xml"])
        module.unlink()
        result = self.call("project_doctor", ok=False)
        self.assertEqual([(item["code"], item["module"]) for item in result["diagnostics"]], [("missing-module", "MODULE_OK.h")])
        archive.write_bytes(b"PK")
        result = self.call("project_doctor", ok=False)
        self.assertEqual({item["code"] for item in result["diagnostics"] if item["severity"] == "error"}, {"missing-module", "ui-zip"})
        self.assertEqual((result["uiZipCount"], result["validUiZipCount"]), (1, 0))
        self.assertEqual(result["errorCount"], 2)
        with ZipFile(archive, "w") as bundle:
            bundle.writestr("bad.xml", "<head/><unknown/>")
        diagnostic = self.call("interface_check", ok=False)["diagnostics"][0]
        self.assertEqual((diagnostic["file"], diagnostic["member"]), (str(archive), "bad.xml"))
        with ZipFile(archive, "w") as bundle:
            bundle.writestr("image.png", b"binary fixture")
        archive.write_bytes(archive.read_bytes().replace(b"binary fixture", b"binary changed"))
        diagnostic = self.call("interface_check", ok=False)["diagnostics"][0]
        self.assertEqual(diagnostic["member"], "image.png")
        self.assertIn("CRC", diagnostic["message"])

    def test_required_layouts_are_not_skipped_on_disk_or_in_zip(self):
        self.call("project_open", project_file=str(self.first))
        archive = self.first.parent / "UI_ZIP.zip"
        for relative, contents in [("MAIN.xml", b"<invalid/>"), ("布局文件/bad.xml", b"\xff\xfe\x00"),
                                   ("other.xml", "<windowUI><buttonUI></windowUI>".encode("utf-16"))]:
            with self.subTest(relative=relative):
                target = self.first.parent / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(contents)
                with ZipFile(archive, "w") as bundle:
                    bundle.writestr(relative, contents)
                result = self.call("project_doctor", ok=False)
                self.assertEqual(result["errorCount"], 2)
                diagnostics = {Path(item["file"]): item for item in result["diagnostics"]}
                self.assertIn(target, diagnostics)
                self.assertEqual(diagnostics[archive]["member"], relative)
                target.unlink()

    def test_mixed_case_installed_module_identity(self):
        self.call("project_open", project_file=str(self.first))
        first = self.ide / "data/XC-Module/MODULE_Widget.H"
        dependency = first.parent / "Module_Base.XC"
        first.parent.mkdir(parents=True)
        first.write_text("//@依赖 MODULE_BASE.xc\n", encoding="utf-8-sig")
        dependency.touch()
        plan = self.call("module_dependencies", module_file=first.name)
        self.assertEqual(plan["order"], [dependency.name, first.name])
        added = self.call("module_add", module_file="module_widget.h", module_name="Widget")
        self.assertEqual(added["added"], [first.name])
        self.assertIn('name="Widget"', self.first.read_text(encoding="utf-8-sig"))
        self.project("First", '<modules><item path="module_widget.h"/></modules>')
        self.assertEqual(self.call("project_doctor")["diagnostics"], [])
        duplicate = self.ide / "data/XC-Module-dev/mOdUlE_wIDgEt.h"
        duplicate.parent.mkdir(parents=True)
        duplicate.touch()
        diagnostic, = self.call("project_doctor")["diagnostics"]
        self.assertEqual((diagnostic["code"], diagnostic["severity"], diagnostic["module"]),
                         ("ambiguous-module", "warning", "module_widget.h"))

    def test_ui_zip_uncompressed_budget_is_not_corruption(self):
        self.call("project_open", project_file=str(self.first))
        archive = self.first.parent / "UI_ZIP.zip"
        with ZipFile(archive, "w", compression=ZIP_DEFLATED) as bundle:
            for index in range(9):
                bundle.writestr(f"member-{index}.dat", bytes([index + 65]) * (8 * 1024 * 1024))
        for tool in ("interface_check", "project_doctor"):
            result = self.call(tool, ok=False)
            self.assertEqual(result["errorCount"], 1)
            diagnostic = result["diagnostics"][0]
            self.assertEqual((diagnostic["severity"], diagnostic["code"], diagnostic["integrity_failure"]),
                             ("error", "ui-zip-budget", False))
            self.assertIn("64 MiB", diagnostic["message"])

    def test_relative_ide_root_in_build_script(self):
        compiler = self.ide / "data/VC/VC2022/14.41.34120/bin/Hostx64/x64/cl.exe"
        compiler.parent.mkdir(parents=True)
        shutil.copyfile(self.exe, compiler)
        command = ["powershell", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", str(ROOT / "dll/build.ps1"),
                   "-IdeRoot", ".\\" + self.ide.name, "-OutputDirectory", str(self.root / "build output"), "-CompileOnly"]
        subprocess.run(command, cwd=self.root, stdin=subprocess.DEVNULL, check=True, timeout=20)


if __name__ == "__main__":
    unittest.main()
