"""Win32 process and plugin fixtures; never load XCGUI or launch the installed IDE."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'out' / 'review-fixes-process'


def build_host(name, sources, libs, *defines):
    ide = Path(os.environ.get('XC_IDE_ROOT', ROOT.parents[1]))
    vc = ide / 'data/VC/VC2022/14.41.34120'
    sdk = ide / 'data/VC/Windows Kits/10'
    build = OUT / name
    build.mkdir(exist_ok=True, parents=True)
    exe = build / (name + '.exe')
    includes = [ROOT / 'src', vc / 'include', *(sdk / 'Include/10.0.19041.0' / part for part in ('ucrt', 'shared', 'um'))]
    libraries = [vc / 'lib/x64', *(sdk / 'Lib/10.0.19041.0' / part / 'x64' for part in ('ucrt', 'um'))]
    cmd = [str(vc / 'bin/Hostx64/x64/cl.exe'), '/nologo', '/std:c++17', '/EHa', '/utf-8', '/MT', '/O2', '/X', '/DNOMINMAX', *defines]
    cmd += ['/I' + str(path) for path in includes] + [str(ROOT / path) for path in sources]
    cmd += ['/Fe:' + str(exe), '/link', *('/LIBPATH:' + str(path) for path in libraries), 'user32.lib', *libs]
    result = subprocess.run(cmd, cwd=build, env=dict(os.environ, TMP=str(build), TEMP=str(build)),
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
    if result.returncode:
        raise RuntimeError(os.fsdecode(result.stdout))
    return exe


@unittest.skipUnless(os.name == 'nt', 'Win32 host required')
class PluginLifecycle(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.exe = build_host('boot', ['test/plugin_lifecycle_host.cpp', 'src/plugin.cpp'], [], '/DXCMCP_WORKSPACE_NATIVE')

    def test_start_and_exit_aliases(self):
        for mode in ('early', 'normal', 'callback', 'self'):
            with self.subTest(mode=mode):
                subprocess.run([self.exe, mode], cwd=self.exe.parent, check=True, timeout=12)


@unittest.skipUnless(os.name == 'nt', 'Win32 host required')
class ProcessRegressions(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.exe = build_host('process', ['test/native_process_regression_host.cpp', 'test/native_log_stub.cpp',
                                         'src/workspace_files.cpp', 'src/json.cpp', 'src/http.cpp', 'src/instance.cpp', 'src/mcp.cpp'],
                             ['bcrypt.lib', 'winhttp.lib', 'windowscodecs.lib', 'xmllite.lib', 'shlwapi.lib',
                              'ole32.lib', 'ws2_32.lib', 'advapi32.lib'])

    def setUp(self):
        scratch = tempfile.TemporaryDirectory(dir=OUT)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.env = dict(os.environ, TMP=str(self.root), TEMP=str(self.root), LOCALAPPDATA=str(self.root),
                        XC_MCP_TOKEN='process-test', XCMCP_NATIVE_LOG=str(self.root / 'http.log'))

    def host(self, mode, path):
        result = subprocess.run([self.exe, mode, path], cwd=self.root, env=self.env, capture_output=True,
                                encoding='utf-8', errors='replace', timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def runtime(self, args, timeout=12, expected=0, step_timeout=None):
        request = dict(exe=str(self.exe), output=str(self.root), arguments=args, timeout=timeout, expected_exit_code=expected)
        if step_timeout is not None:
            scenario = self.root / 'scenario.json'
            scenario.write_text(json.dumps(dict(version=1, steps=[dict(action='wait_window', title_contains='Owned stub', timeout=step_timeout),
                                                                 dict(action='assert_title', contains='Owned stub'), dict(action='close')])), encoding='utf-8')
            request['scenario'] = str(scenario)
        source = self.root / 'request.json'
        source.write_text(json.dumps(request), encoding='utf-8')
        started = time.monotonic()
        report = Path(self.host('runtime', source))
        elapsed = time.monotonic() - started
        return json.loads(report.read_text(encoding='utf-8')), elapsed

    def test_normal_and_debug_limit_reports(self):
        result, _ = self.runtime(['child-ok'], expected=7)
        self.assertTrue(result['ok'], result.get('error'))
        self.assertEqual((result['exit_code'], result['terminated']), (7, False))
        self.assertIn('normal output', result['debug_output'])
        result, _ = self.runtime(['child-flood'])
        self.assertEqual((result['ok'], result['terminated'], result['error']), (False, True, 'Debug output exceeds limit'))
        self.assertGreater(len(result['debug_output']), 3 * 1024 * 1024)
        self.assertLessEqual(len(result['debug_output']), 4 * 1024 * 1024)

    def test_window_handshake_and_deadlines(self):
        result, _ = self.runtime(['child-window', '0', '0'], step_timeout=3)
        self.assertTrue(result['ok'], result.get('error'))
        for total, step, delay, bound in [(1, 10, 0, 2.5), (12, 2, 1400, 3.1)]:
            with self.subTest(total=total, step=step):
                result, elapsed = self.runtime(['child-window', str(delay), '8000'], total, step_timeout=step)
                self.assertEqual((result['ok'], result['terminated']), (False, True))
                self.assertIn('timed out', result['error'])
                self.assertTrue((Path(result['directory']) / 'handshake').exists())
                self.assertLess(elapsed, bound)

    def test_crlf_compiler_diagnostics(self):
        output = 'source.cpp(4) : error C1234: message\r\nother.cpp : 警告 C4567: 注意\r\n'
        source = self.root / 'build.log'
        source.write_bytes(output.encode())
        result = json.loads(self.host('diagnostics', source))
        self.assertEqual((result['errorCount'], result['warningCount'], result['output']), (1, 1, output))
        self.assertEqual([row['message'] for row in result['diagnostics']], ['message', '注意'])

    def test_code_check_failure_overrides_completion(self):
        source = self.root / 'check.log'
        success = '编译完成, 耗时 12ms\r\n错误列表: 错误(0)'
        diagnostic = ('检查代码失败\r\n----- 🐞错误列表: -----\r\n'
                      '🐛检查错误: E:\\app\\regression_host_game.xc(452), 列(154-166)\r\n未定义:minimize_box')
        for error in (diagnostic, '🐞*检查代码失败', '🐞*代码检查失败, main.xc(2)',
                      '检查错误：未定义:minimize_box', '错误列表: 共有(1)个错误'):
            with self.subTest(error=error):
                source.write_bytes((error + '\r\n' + success).encode())
                result = json.loads(self.host('diagnostics', source))
                self.assertTrue(result['failed'])
                self.assertFalse(result['compiled'] or result['ok'])
                self.assertEqual(result['errorCount'], 1)
                if error == diagnostic:
                    row = result['diagnostics'][0]
                    self.assertEqual((row['line'], row['column'], row['message']), (452, 154, '未定义:minimize_box'))
        source.write_bytes(('C:\\检查代码失败\\test.cpp : warning C4996: test\r\n' + success).encode())
        self.assertTrue(json.loads(self.host('diagnostics', source))['ok'])

    def private(self, mode):
        config = self.root / 'install/data/config/config.config'
        config.parent.mkdir(parents=True)
        config.write_text('<config/>', encoding='utf-8')
        shutil.copyfile(self.exe, self.root / 'install/炫彩IDE.exe')
        return json.loads(self.host(mode, self.root))

    def test_stopped_http(self):
        self.assertEqual(self.private('stop')['status'], 'stopped')

    def test_foreign_window_rejected(self):
        self.assertEqual(self.private('foreign')['status'], 'stopped')

    def test_idle_reclaims_private_copy(self):
        self.assertEqual(self.private('idle')['status'], 'stopped')

    def test_shutdown_rejects_ready_unpublished_instance(self):
        self.assertEqual(self.private('late'), {})

    def test_blocked_list_does_not_block_job_shutdown(self):
        self.assertEqual(self.private('list-shutdown'), {})


if __name__ == '__main__':
    unittest.main(verbosity=2)
