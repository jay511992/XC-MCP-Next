#include "../src/workspace_process.cpp"
#include "http.hpp"
#include "mcp.hpp"
#include "plug_abi.h"
#include <iostream>

namespace {
using namespace workspace;
fs::path fixtureProject;
HWND fixtureWindow;
DWORD replyDelay;
LRESULT CALLBACK receive(HWND hwnd, UINT message, WPARAM word, LPARAM param) {
    if (message == WM_COPYDATA) {
        const auto *data = reinterpret_cast<COPYDATASTRUCT *>(param);
        if (data->dwData != 0x58435431 || data->cbData != sizeof(RuntimeRequest))
            return 0;
        write(fs::path(_wgetenv(L"CLI_ANYTHING_XCIDE_TEST_DIR")) / L"handshake", "sent");
        Sleep(replyDelay);
        return 0x58435431;
    }
    if (message == WM_CLOSE) {
        if (!fixtureProject.empty())
            write(fixtureProject.wstring() + L".closed", "WM_CLOSE");
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(hwnd, message, word, param);
}
HWND makeWindow() {
    WNDCLASSW cls{};
    cls.hInstance = GetModuleHandleW(nullptr);
    cls.lpszClassName = L"XCMCPPrivateStub";
    cls.lpfnWndProc = receive;
    require(RegisterClassW(&cls) || GetLastError() == ERROR_CLASS_ALREADY_EXISTS, "register window");
    HWND window = CreateWindowExW(0, cls.lpszClassName, L"Owned stub", WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                                  0, 0, 200, 180, nullptr, nullptr, cls.hInstance, nullptr);
    require(window, "create window");
    return window;
}
int serve() {
    fixtureWindow = makeWindow();
    if (!fixtureProject.empty()) {
        if (fixtureProject.stem() == L"ambiguous") makeWindow();
        require(::http::start(0, mcp::handle), "start stub HTTP");
    }
    MSG message;
    while (GetMessageW(&message, nullptr, 0, 0) > 0) DispatchMessageW(&message);
    if (!fixtureProject.empty()) ::http::stop();
    return 0;
}
J privateTest(const std::wstring &mode, const fs::path &root) {
    Session session;
    Context context{object(), session, root / L"install", root / L"main.xcproj"};
    auto dir = root / L"session";
    context.args.set("directory", pathText(dir));
    context.args.set("root", pathText(root));
    context.args.set("instance", pathText(dir));
    context.args.set("tool", std::string("xc_server"));
    context.args.set("args_json", std::string("{\"action\":\"stop\"}"));
    context.args.set("timeout", 8);
    if (mode == L"late") {
        fs::create_directory(dir);
        std::thread closer;
        bool rejected = false, waited = false;
        fs::path base;
        {
            PrivateStart pending;
            auto ide = std::make_shared<PrivateIde>(context.ide, context.project, dir, 60);
            ide->ready(8);
            base = ide->base;
            closer = std::thread(stopProcesses);
            while (true) {
                { std::lock_guard<std::mutex> lock(processMutex); if (stoppingJobs) break; }
                Sleep(1);
            }
            waited = WaitForSingleObject(closer.native_handle(), 50) == WAIT_TIMEOUT;
            try { publishPrivate("late", ide); }
            catch (const std::exception &error) { rejected = std::string(error.what()) == "Plugin is closing"; }
        }
        closer.join();
        require(waited && rejected && privateInstances.empty() && !idleReaper.joinable() && jobs.empty() &&
                !fs::exists(base) && !fs::exists(dir / L"instance.json"), "late publication or incomplete shutdown");
        return object();
    }
    if (mode == L"idle") context.args.set("idle_timeout", J(0.25));
    if (mode == L"foreign") context.project = root / L"ambiguous.xcproj";
    auto first = processTool("ide_start", context);
    auto base = path(str(first, "ide_root"));
    if (mode == L"list-shutdown") {
        auto ide = privateInstances.at(lower(pathText(dir)));
        std::unique_lock<std::recursive_mutex> lock(ide->access);
        std::thread listing([&] { processTool("ide_list", context); });
        bool waiting = WaitForSingleObject(listing.native_handle(), 100) == WAIT_TIMEOUT;
        std::thread closing(stopProcesses);
        bool killed = WaitForSingleObject(ide->child->process.h, 1500) == WAIT_OBJECT_0;
        lock.unlock();
        listing.join();
        closing.join();
        require(waiting && killed, "blocked list prevented shutdown from terminating its job");
        return object();
    }
    if (mode == L"idle") {
        auto limit = GetTickCount64() + 8000;
        while (GetTickCount64() < limit && (fs::exists(base) || number(processTool("ide_list", context), "count")))
            Sleep(20);
        require(!fs::exists(base) && number(processTool("ide_list", context), "count") == 0,
                "idle instance still owns its private resources");
    } else {
        require(flag(processTool("ide_call", context), "ok"), "stop stub HTTP");
        if (mode == L"foreign") {
            Context other{context.args, session, context.ide, root / L"other.xcproj"};
            auto otherDir = root / L"other";
            other.args.set("directory", pathText(otherDir));
            other.args.set("instance", pathText(otherDir));
            auto second = processTool("ide_start", other);
            auto ide = privateInstances.at(lower(pathText(dir)));
            const auto &original = get(get(first, "identity"), "hwnd");
            ide->identity.set("hwnd", get(get(second, "identity"), "hwnd"));
            bool rejected = false;
            try { processTool("ide_stop", context); } catch (const std::exception &) { rejected = true; }
            require(rejected && !fs::exists(other.project.wstring() + L".closed") &&
                    !fs::exists(context.project.wstring() + L".closed"), "closed an unverified window");
            ide->identity.set("hwnd", original);
            processTool("ide_stop", other);
        }
        processTool("ide_stop", context);
        require(!fs::exists(base), "private copy survived stop");
    }
    require(read(context.project.wstring() + L".closed") == "WM_CLOSE", "did not close normally");
    return parseJson(read(dir / L"instance.json"));
}
}
namespace xi {
HMODULE g_hSelf = nullptr;
HWND mainHwnd() { return fixtureWindow; }
int getProjectRaw(void **name, void **file, void **dir) {
    *name = *dir = nullptr;
    *file = (void *)fixtureProject.c_str();
    return 0;
}
void logLine(const wchar_t*, ...) {}
}
namespace tools {
js::Value list() { return js::Value::arr(); }
js::Value listCached() { return list(); }
std::string call(const std::string &name, const js::Value &args, bool &error) {
    if (name == "xc_server" && workspace::str(args, "action") == "stop") {
        ::http::stop(true);
        return "{\"ok\":true}";
    }
    error = true;
    return "{\"ok\":false}";
}
}
int wmain(int argc, wchar_t **argv) {
    using namespace workspace;
    try {
        require(argc >= 2, "missing fixture mode");
        std::wstring mode = argv[1];
        if (fs::path(mode).extension() == L".xcproj") {
            fixtureProject = mode;
            return serve();
        }
        if (mode == L"child-ok") { OutputDebugStringA("normal output"); return 7; }
        if (mode == L"child-flood") {
            std::string block(16000, 'a');
            for (int count = 0; count < 350; ++count) OutputDebugStringA(block.c_str());
            return 0;
        }
        if (mode == L"child-window" && argc == 4) {
            Sleep(_wtoi(argv[2]));
            replyDelay = _wtoi(argv[3]);
            return serve();
        }
        require(argc == 3, "missing fixture input");
        if (mode == L"diagnostics") std::cout << parseCompiler(read(argv[2])).dump();
        else if (mode == L"runtime") {
            Session session;
            Context context{parseJson(read(argv[2])), session};
            std::cout << str(runtime(context), "report");
        } else std::cout << privateTest(mode, argv[2]).dump();
        stopProcesses();
        return 0;
    } catch (const std::exception &error) {
        std::cerr << error.what() << std::endl;
        stopProcesses();
        return 1;
    }
}
