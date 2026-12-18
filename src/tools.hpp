#pragma once

#include <string>
#include <string_view>
#include "json.hpp"

namespace tools {

// Startup checks and explicit builds use different wording. A location and
// error-count footer are optional, and may arrive in a later output snapshot.
inline bool codeCheckFailed(std::string_view output) {
    while (!output.empty()) {
        auto end = output.find('\n');
        auto line = output.substr(0, end);
        while (!line.empty()) {
            if (line.front() == ' ' || line.front() == '\t' || line.front() == '*') line.remove_prefix(1);
            else if (line.substr(0, 4) == "🐞" || line.substr(0, 4) == "🐛") line.remove_prefix(4);
            else break;
        }
        for (std::string_view marker : {"检查代码失败", "代码检查失败", "解析代码失败", "代码解析失败",
                                        "检查错误:", "检查错误：", "解析错误:", "解析错误："})
            if (line.substr(0, marker.size()) == marker) return true;
        if (end == std::string_view::npos) break;
        output.remove_prefix(end + 1);
    }
    return false;
}

void installUi();  // Called on the IDE UI thread before accepting tool requests.
void shutdownUi(); // Cancel queued work before joining HTTP workers.
js::Value list();
// tools/list 的预编码快照：只构建一次，后续请求零解析零序列化。
js::Value listCached();
std::string call(const std::string& name, const js::Value& args, bool& isError);

}
