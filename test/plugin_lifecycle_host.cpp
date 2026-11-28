#include "http.hpp"
#include "mcp.hpp"
#include "mcp_log.hpp"
#include "plug_abi.h"
#include <atomic>
#include <cstdlib>

extern "C" BOOL OnInitPlug(void*, HWND, int, int);
extern "C" BOOL OnPlugInit(void*, HWND, int, int);
extern "C" BOOL OnExitPlug();
extern "C" BOOL OnPlugExit();

namespace {
std::string mode;
std::atomic<int> installed{0}, stopped{0}, starts{0}, probes{0}, banners{0}, uiCalls{0};
HANDLE gate;
DWORD owner;
HWND window;
void check(bool ok) { if (!ok) std::abort(); }
void shutdownPart(int order) {
    check(owner == GetCurrentThreadId() && xi::g_funSet && ++stopped == order);
}
LRESULT CALLBACK receive(HWND target, UINT message, WPARAM word, LPARAM param) {
    if (message == WM_APP) {
        ++uiCalls;
        return 1;
    }
    return DefWindowProcW(target, message, word, param);
}
int fakeAbi(xi::Data*) { return 0; }
}
namespace xi {
FunSet g_funSet = nullptr;
HWND g_hMainFrame = nullptr;
int g_ver = 0;
HMODULE g_hSelf = nullptr;
bool getHele(int, HELEx*) {
    ++probes;
    if (mode == "callback") {
        SetEvent(gate);
        check(SendMessageW(window, WM_APP, 0, 0) == 1);
    } else if (mode == "self") {
        check(!OnPlugExit());
        SetEvent(gate);
    }
    return false;
}
bool debugAddString(const wchar_t*) { ++banners; return true; }
void logLine(const wchar_t*, ...) {}
}
namespace tools {
void installUi() { ++installed; }
void shutdownUi() { shutdownPart(1); }
}
namespace dialogs {
void install() { ++installed; }
void shutdown() { shutdownPart(2); }
}
namespace mcp_log {
void install() { ++installed; }
void shutdown() { shutdownPart(3); }
void notice(const std::string&) { SetEvent(gate); }
}
namespace workspace { void shutdown() { shutdownPart(4); } }
namespace http {
bool start(int, Handler) { ++starts; return true; }
void stop(bool) { shutdownPart(5); }
int port() { return 1; }
std::string instanceId() { return "fixture"; }
}
namespace mcp { std::string handle(const std::string&) { return {}; } }

int main(int argc, char** argv) {
    check(argc == 2);
    mode = argv[1];
    owner = GetCurrentThreadId();
    gate = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    WNDCLASSW cls{};
    cls.lpfnWndProc = receive;
    cls.lpszClassName = L"XCMCPBootFixture";
    cls.hInstance = GetModuleHandleW(nullptr);
    check(RegisterClassW(&cls) != 0);
    window = CreateWindowExW(0, cls.lpszClassName, L"", 0, 0, 0, 0, 0, HWND_MESSAGE, nullptr, cls.hInstance, nullptr);
    check(gate && window && OnPlugInit((void*)fakeAbi, window, 1, 0) && OnInitPlug((void*)fakeAbi, window, 1, 0));
    if (mode != "early") check(WaitForSingleObject(gate, 10000) == WAIT_OBJECT_0);
    if (mode == "callback") {
        auto until = GetTickCount64() + 3000;
        while (!(HIWORD(GetQueueStatus(QS_SENDMESSAGE)) & QS_SENDMESSAGE)) {
            check(GetTickCount64() < until);
            Sleep(1);
        }
    }
    auto before = GetTickCount64();
    check(OnExitPlug() && OnPlugExit() && !OnInitPlug((void*)fakeAbi, window, 1, 0));
    check(GetTickCount64() - before < 1500 && installed == 3 && stopped == 5 && !xi::g_funSet);
    check(probes == (mode != "early") && starts == (mode == "normal") && banners == starts.load());
    check(uiCalls == (mode == "callback"));
    DestroyWindow(window);
    CloseHandle(gate);
}
