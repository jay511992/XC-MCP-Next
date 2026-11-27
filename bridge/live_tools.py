"""Forward only the tools advertised by one identified XC-MCP-Next DLL."""

import itertools
import json
import time

from mcp.types import CallToolResult, Tool

import instances


class LiveTools:
    def __init__(self):
        self.target = instances.resolve(deadline=time.monotonic() + 3)
        if not self.target.instance_id:
            raise ValueError("IDE 未提供可验证的实例 ID；不会绑定旧版无身份 HTTP 服务。")
        self.ids = itertools.count(1)
        self.request("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                                    "clientInfo": {"name": "xc-mcp-next-extension", "version": "1.0.0"}}, 3)
        self.target.post({"jsonrpc": "2.0", "method": "notifications/initialized"}, timeout=3)
        listed = self.request("tools/list", {}, 3).get("tools")
        if not isinstance(listed, list):
            raise ValueError("IDE 工具目录无效。")
        self.tools = {}
        for item in listed:
            tool = Tool.model_validate(item)
            if tool.name.startswith("xc_"):
                if tool.name in self.tools:
                    raise ValueError(f"IDE 工具名重复：{tool.name}")
                tool.inputSchema = {"type": "object", **tool.inputSchema}
                self.tools[tool.name] = tool

    def request(self, method, params, timeout):
        request_id = next(self.ids)
        reply = json.loads(self.target.post({"jsonrpc": "2.0", "id": request_id,
                                             "method": method, "params": params}, timeout=timeout))
        if not isinstance(reply, dict) or reply.get("jsonrpc") != "2.0" or reply.get("id") != request_id:
            raise ValueError("IDE 返回的 JSON-RPC 响应与请求不符。")
        if not isinstance(reply.get("result"), dict) or "error" in reply:
            raise ValueError(f"IDE {method} 失败：{reply.get('error', 'missing result')}")
        return reply["result"]

    def call(self, name, arguments):
        if name not in self.tools:
            raise ValueError(f"工具不在绑定实例的目录中：{name}")
        return CallToolResult.model_validate(self.request("tools/call", {"name": name, "arguments": arguments}, 120))
