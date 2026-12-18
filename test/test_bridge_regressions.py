"""Offline dispatch, output freshness and stdio transport regression tests."""

import json
from pathlib import Path
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "bridge"), str(ROOT / "xcbuild")]
import stdio_bridge
import xcbuild


DONE = "⏱*编译完成, 耗时: 12ms\n"
ZERO = "----- 🐞错误列表: 错误(0)-----\n"
SUCCESS = DONE + ZERO
DIAGNOSTIC = "main.xc(7): 错误 C1234: bad token\n"
CHECK_ERROR = ("检查代码失败\r\n----- 🐞错误列表: -----\r\n"
               "🐛检查错误: E:\\app\\regression_host_game.xc(452), 列(154-166)\r\n未定义:minimize_box\r\n")


class BuildResultTests(unittest.TestCase):
    def run_case(self, run, samples, *, dispatch=None, is_error=False, timeout=4, late=False):
        target = mock.Mock(info={"instanceId": "offline", "pid": 123, "url": "offline"})
        clock = [0.0]
        reads, commands = [], []

        def advance(seconds):
            clock[0] += seconds

        def post(request, timeout):
            params = request["params"]
            error = False
            if params["name"] == "xc_get_output":
                self.assertEqual(params["arguments"]["tailLines"], 0)
                sample = samples[min(len(reads), len(samples) - 1)]
                reads.append(sample)
                if isinstance(sample, TimeoutError):
                    advance(timeout)
                    raise sample
                if late and len(reads) == 2:
                    advance(timeout + .1)
                value = {"ok": True, "text": sample}
            elif params["name"] == "xc_get_project":
                value = {"ok": True, "name": "offline"}
            else:
                commands.append(params["name"])
                value = {"ok": True} if dispatch is None else dispatch
                error = is_error
            return json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": {
                "content": [{"type": "text", "text": json.dumps(value)}], "isError": error}})

        target.post.side_effect = post
        client = xcbuild.IdeClient(target=target)
        proc = mock.Mock()
        proc.restart.return_value = 0
        with mock.patch.object(xcbuild, "IdeClient", return_value=client), \
                mock.patch.object(xcbuild, "BUILD_TIMEOUT", timeout), \
                mock.patch.object(xcbuild.time, "monotonic", side_effect=lambda: clock[0]), \
                mock.patch.object(xcbuild.time, "sleep", side_effect=advance):
            if run:
                result, raw = xcbuild._run_once(__file__, proc)
            else:
                result = xcbuild._build_once(__file__, proc, False, timeout)
                raw = result["raw"]
        self.assertEqual(commands, ["xc_menu_cmd" if run else "xc_build"])
        self.assertEqual(result["instanceId"], "offline")
        return result, raw, reads

    def test_rejected_dispatch_never_polls_or_uses_old_success(self):
        for run in (False, True):
            for payload, is_error in (({"ok": False}, False), ({"ok": True}, True), ({}, False)):
                with self.subTest(run=run, payload=payload, is_error=is_error):
                    result, raw, reads = self.run_case(run, [SUCCESS], dispatch=payload, is_error=is_error)
                    self.assertFalse(result["ok"])
                    self.assertIn("未确认投递", result["error"])
                    self.assertEqual((raw, len(reads)), ("", 1))

    def test_unreadable_nonempty_window_is_not_a_predispatch_baseline(self):
        client = xcbuild.IdeClient(target=mock.Mock())
        with mock.patch.object(client, "call", return_value={"ok": True, "text": "", "length": 72}) as call:
            with self.assertRaisesRegex(ValueError, "长度非零但读取为空"):
                xcbuild._compile_result(client, "xc_build", {}, 1)
            self.assertEqual([entry.args[0] for entry in call.call_args_list], ["xc_get_output"])

    def test_startup_check_failure_is_not_discarded_as_old_output(self):
        client = mock.Mock()
        client.output.return_value = CHECK_ERROR + SUCCESS
        result, raw = xcbuild._compile_result(client, "xc_build", {}, 4)
        client.call.assert_not_called()
        self.assertEqual(raw, CHECK_ERROR + SUCCESS)
        self.assertTrue(result["failed"])
        self.assertFalse(result["ok"] or result["compiled"])
        self.assertEqual(result["errorCount"], 1)
        self.assertEqual(result["errors"], [{"kind": "check", "file": r"E:\app\regression_host_game.xc",
                                             "line": 452, "col1": 154, "col2": 166, "message": "未定义:minimize_box"}])
        client.output.return_value = "错误列表: 共有(2)个错误"
        result, _ = xcbuild._compile_result(client, "xc_build", {}, 4)
        client.call.assert_not_called()
        self.assertFalse(result["ok"])
        self.assertEqual(result["errorCount"], 2)

    def test_check_failure_survives_missing_or_misleading_footer(self):
        for text in (CHECK_ERROR, "🐞*代码检查失败, main.xc(2)", "检查错误：未定义:minimize_box",
                     "解析代码失败\n" + SUCCESS, "错误列表: 错误(1)\n" + SUCCESS):
            with self.subTest(text=text):
                result, _, _ = self.run_case(False, ["", text])
                self.assertTrue(result["failed"])
                self.assertFalse(result["ok"] or result["compiled"] or result.get("timedOut"))
                self.assertEqual(result["errorCount"], 1)
        result, _, _ = self.run_case(True, ["", "检查代码失败", CHECK_ERROR + SUCCESS])
        self.assertEqual(result["errors"][0]["line"], 452)
        self.assertFalse(result["ok"])
        self.assertTrue(xcbuild.parse_output("C:\\检查代码失败\\a.cpp(2): 警告 C1234: test\n" + SUCCESS)["ok"])

    def test_old_and_partial_output_cannot_succeed(self):
        for run in (False, True):
            for after in (SUCCESS, SUCCESS + "progress\n", SUCCESS + DONE, SUCCESS + ZERO, "prefix\n" + SUCCESS):
                with self.subTest(run=run, after=after):
                    result, _, _ = self.run_case(run, [SUCCESS, after])
                    self.assertFalse(result["ok"])
                    self.assertTrue(result["timedOut"])
        self.assertFalse(xcbuild.parse_output(DONE)["ok"])

    def test_new_complete_results_and_terminal_failures(self):
        for run in (False, True):
            for text, ok in ((SUCCESS, True), (DONE + "错误列表: 共有(0)个错误", True),
                             ("错误列表: 共有(2)个错误", False), (DIAGNOSTIC + SUCCESS, False),
                             ("🐞*编译失败, 错误码: -7\n" + ZERO, False), ("跳过编译", False)):
                with self.subTest(run=run, text=text):
                    result, raw, _ = self.run_case(run, [SUCCESS, SUCCESS + text])
                    self.assertIs(result["ok"], ok)
                    self.assertFalse(result.get("timedOut"))
                    self.assertEqual(raw, text)

    def test_transient_prefix_cannot_replay_predispatch_output(self):
        for run in (False, True):
            for partial in ("", DONE[:9], DONE):
                for suffix in ("", "progress\n"):
                    with self.subTest(run=run, partial=partial, suffix=suffix):
                        result, raw, _ = self.run_case(run, [SUCCESS, partial, SUCCESS + suffix])
                        self.assertFalse(result["ok"])
                        self.assertTrue(result["timedOut"])
                        self.assertEqual(raw, suffix)
                result, raw, _ = self.run_case(run, [SUCCESS, partial, SUCCESS + SUCCESS])
                self.assertTrue(result["ok"])
                self.assertEqual(raw, SUCCESS)

    def test_replaced_window_can_reuse_summary_after_a_new_completion(self):
        new_success = DONE.replace("12ms", "39ms") + ZERO
        for run in (False, True):
            for before in (ZERO, SUCCESS):
                with self.subTest(run=run, before=before):
                    result, raw, _ = self.run_case(run, [before, new_success])
                    self.assertTrue(result["ok"])
                    self.assertEqual(raw, new_success)
                    result, _, _ = self.run_case(run, [before, "new window\n", "new window\n" + new_success])
                    self.assertTrue(result["ok"])
            result, _, _ = self.run_case(run, [SUCCESS, "new window\n", "new window\n" + SUCCESS])
            self.assertFalse(result["ok"])

    def test_long_continuous_output_preserves_completion_but_disjoint_window_fails_closed(self):
        later = "progress\n" * 220 + ZERO
        success, _, _ = self.run_case(False, ["", DONE, DONE + later])
        self.assertTrue(success["ok"])
        for partial in (DONE, DIAGNOSTIC):
            with self.subTest(partial=partial):
                result, raw, _ = self.run_case(False, ["", partial, "new window\n" + SUCCESS])
                self.assertFalse(result["ok"])
                self.assertIn(partial, raw)
                self.assertIn("输出窗格被替换", result["error"])
                if partial == DIAGNOSTIC:
                    self.assertEqual(result["errorCount"], 1)

    def test_poll_timeout_retries_read_only_and_honors_total_budget(self):
        for run in (False, True):
            with self.subTest(run=run):
                result, _, reads = self.run_case(run, ["", DONE, TimeoutError(), SUCCESS], timeout=180)
                self.assertTrue(result["ok"])
                self.assertEqual(len(reads), 4)
                late, _, _ = self.run_case(run, ["", SUCCESS], late=True)
                self.assertFalse(late["ok"])
                self.assertTrue(late["timedOut"])

    def test_output_limit_fails_closed(self):
        with mock.patch.object(xcbuild, "OUTPUT_LIMIT", 256):
            result, _, _ = self.run_case(False, ["", "x" * 257 + SUCCESS])
        self.assertFalse(result["ok"])
        self.assertIn("上限", result["error"])
        client = xcbuild.IdeClient(target=mock.Mock())
        with mock.patch.object(client, "call", return_value={"ok": True, "text": SUCCESS, "truncated": True}):
            with self.assertRaisesRegex(ValueError, "上限"):
                client.output()

    def test_first_replacement_does_not_discard_repeated_error_diagnostics(self):
        result, _, _ = self.run_case(False, ["old\n" + DIAGNOSTIC, "new\n" + DIAGNOSTIC + SUCCESS])
        self.assertFalse(result["ok"])
        self.assertEqual(result["errorCount"], 1)


class ForwardBudgetTests(unittest.TestCase):
    def request(self, name, **arguments):
        return {"method": "tools/call", "params": {"name": name, "arguments": arguments}, "id": 1}

    def test_long_ordinary_and_serial_batch_budgets(self):
        target = mock.Mock()
        target.post.return_value = "{}"
        short = self.request("xc_get_project", timeout=1000)
        build = self.request("xcide_build")
        maximum = self.request("xcide_build", timeout=1200)
        cases = [(short, 120), ([short, short], 120), (self.request("xcide_build", dry_run=True), 120),
                 (build, 540), (maximum, 1500), ([build, maximum], 2040),
                 (self.request("xcide_runtime_test", timeout=1200), 1350)]
        with mock.patch.object(stdio_bridge, "_bound_target", return_value=target):
            for request, expected in cases:
                with self.subTest(request=request):
                    raw = json.dumps(request)
                    self.assertEqual(stdio_bridge.forward(raw), "{}")
                    target.post.assert_called_with(raw, timeout=expected)

    def test_timeout_marks_state_unknown_without_resending(self):
        target = mock.Mock()
        target.post.side_effect = TimeoutError("socket")
        with mock.patch.object(stdio_bridge, "_bound_target", return_value=target), \
                self.assertRaisesRegex(TimeoutError, "状态未知.*不要盲目重试"):
            stdio_bridge.forward(json.dumps(self.request("xcide_build")))
        target.post.assert_called_once()


if __name__ == "__main__":
    unittest.main()
