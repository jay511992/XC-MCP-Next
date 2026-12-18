#include "tools.hpp"
#include "workspace_internal.hpp"
#include <algorithm>
#include <atomic>
#include <bcrypt.h>
#include <condition_variable>
#include <functional>
#include <future>
#include <regex>
#include <set>
#include <shlwapi.h>
#include <sstream>
#include <thread>
#include <wincodec.h>
#include <winhttp.h>
#include <winioctl.h>

namespace workspace {
namespace {
struct Handle {
    HANDLE h = nullptr;
    explicit Handle(HANDLE p = nullptr) : h(p == INVALID_HANDLE_VALUE ? nullptr : p) {}
    ~Handle() {
        if (h)
            CloseHandle(h);
    }
    Handle(const Handle &) = delete;
    Handle &operator=(const Handle &) = delete;
};
struct Internet {
    HINTERNET h = nullptr;
    explicit Internet(HINTERNET p) : h(p) {
        require(h != nullptr, "WinHTTP failed: " + std::to_string(GetLastError()));
    }
    ~Internet() {
        WinHttpCloseHandle(h);
    }
    Internet(const Internet &) = delete;
};
std::mutex processMutex;
std::set<HANDLE> jobs;
bool stoppingJobs = false;
std::wstring quote(const std::wstring &s) {
    std::wstring r = L"\"";
    size_t slashes = 0;
    for (auto c : s) {
        if (c == L'\\') {
            ++slashes;
            continue;
        }
        r.append(c == L'"' ? slashes * 2 + 1 : slashes, L'\\');
        r += c;
        slashes = 0;
    }
    r.append(slashes * 2, L'\\');
    return r + L'"';
}
std::string randomToken() {
    unsigned char bytes[16];
    require(BCryptGenRandom(nullptr, bytes, sizeof(bytes), BCRYPT_USE_SYSTEM_PREFERRED_RNG) >= 0,
            "Random token failed");
    std::string s;
    for (auto b : bytes) {
        s += "0123456789abcdef"[b >> 4];
        s += "0123456789abcdef"[b & 15];
    }
    return s;
}
struct Desktop {
    HDESK handle = nullptr;
    std::string token, name;
    Desktop() {
        token = randomToken();
        name = "xcide-test-" + token;
        handle = CreateDesktopW(wide(name).c_str(), nullptr, nullptr, 0,
                                DESKTOP_CREATEWINDOW | DESKTOP_ENUMERATE | DESKTOP_READOBJECTS |
                                    DESKTOP_WRITEOBJECTS | DESKTOP_SWITCHDESKTOP,
                                nullptr);
        require(handle != nullptr, "Cannot create private desktop");
    }
    ~Desktop() {
        if (handle)
            CloseDesktop(handle);
    }
};
struct ThreadDesktop {
    HDESK previous;
    explicit ThreadDesktop(HDESK selected) : previous(GetThreadDesktop(GetCurrentThreadId())) {
        require(!!SetThreadDesktop(selected), "Cannot select private thread desktop");
    }
    ~ThreadDesktop() {
        SetThreadDesktop(previous);
    }
};
struct EnvironmentLess {
    bool operator()(const std::wstring &a, const std::wstring &b) const {
        return _wcsicmp(a.c_str(), b.c_str()) < 0;
    }
};
std::vector<wchar_t> environment(const std::map<std::wstring, std::wstring> &overrides) {
    std::map<std::wstring, std::wstring, EnvironmentLess> values;
    LPWCH all = GetEnvironmentStringsW();
    require(all, "Cannot read environment");
    for (auto p = all; *p; p += wcslen(p) + 1) {
        std::wstring item = p;
        auto at = item.find(L'=', item[0] == L'=' ? 1 : 0);
        if (at != std::wstring::npos)
            values[item.substr(0, at)] = item.substr(at + 1);
    }
    FreeEnvironmentStringsW(all);
    for (auto &i : overrides)
        values[i.first] = i.second;
    std::vector<wchar_t> block;
    for (auto &i : values) {
        auto pair = i.first + L"=" + i.second;
        block.insert(block.end(), pair.begin(), pair.end());
        block.push_back(0);
    }
    block.push_back(0);
    return block;
}
struct Child {
    Handle process, job;
    DWORD pid = 0;
    bool debug = false, exited = false, terminated = false, unhandled = false, initialBreakpoint = false;
    DWORD exitCode = STILL_ACTIVE;
    std::string debugText;
    bool outputLimitReached = false;
    Child(const fs::path &exe, const std::vector<std::string> &args, const fs::path &cwd, Desktop &desktop,
          const std::map<std::wstring, std::wstring> &env, bool debugging)
        : job(CreateJobObjectW(nullptr, nullptr)), debug(debugging) {
        require(job.h, "Cannot create child job");
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {};
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        require(!!SetInformationJobObject(job.h, JobObjectExtendedLimitInformation, &limits, sizeof(limits)),
                "Cannot set job limits");
        auto block = environment(env);
        auto command = quote(exe.wstring());
        for (auto &a : args)
            command += L" " + quote(wide(a));
        STARTUPINFOW startup = {sizeof(startup)};
        auto desktopName = wide(desktop.name);
        startup.lpDesktop = desktopName.data();
        startup.dwFlags = STARTF_USESHOWWINDOW;
        startup.wShowWindow = SW_SHOWNORMAL;
        PROCESS_INFORMATION pi = {};
        {
            std::lock_guard<std::mutex> lock(processMutex);
            require(!stoppingJobs, "Plugin is closing");
        }
        require(!!CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, FALSE,
                                 CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT |
                                     (debug ? DEBUG_ONLY_THIS_PROCESS : 0),
                                 block.data(), cwd.c_str(), &startup, &pi),
                "Cannot launch selected executable: " + std::to_string(GetLastError()));
        process.h = pi.hProcess;
        pid = pi.dwProcessId;
        Handle thread(pi.hThread);
        if (!AssignProcessToJobObject(job.h, process.h)) {
            TerminateProcess(process.h, 1);
            throw std::runtime_error("Cannot assign selected child to job");
        }
        std::unique_lock<std::mutex> lock(processMutex);
        if (stoppingJobs) {
            lock.unlock();
            kill();
            throw std::runtime_error("Plugin is closing");
        }
        jobs.insert(job.h);
        if (ResumeThread(thread.h) == DWORD(-1)) {
            jobs.erase(job.h);
            lock.unlock();
            kill();
            throw std::runtime_error("Cannot resume selected child");
        }
    }
    void pump(DWORD wait = 20, bool collectOutput = true) {
        if (debug && !exited) {
            DEBUG_EVENT event = {};
            if (WaitForDebugEventEx(&event, wait)) {
                struct Continue {
                    DEBUG_EVENT &event;
                    DWORD status = DBG_CONTINUE;
                    ~Continue() {
                        ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status);
                    }
                } continuation{event};
                if (collectOutput && !outputLimitReached && event.dwDebugEventCode == OUTPUT_DEBUG_STRING_EVENT) {
                    auto &d = event.u.DebugString;
                    size_t n = d.nDebugStringLength;
                    std::string raw(n, '\0');
                    SIZE_T got = 0;
                    if (n && ReadProcessMemory(process.h, d.lpDebugStringData, raw.data(), n, &got)) {
                        std::wstring text;
                        if (d.fUnicode) {
                            text.resize(got / 2);
                            memcpy(text.data(), raw.data(), text.size() * 2);
                            auto end = text.find(L'\0');
                            if (end != std::wstring::npos)
                                text.resize(end);
                        } else {
                            raw.resize(got);
                            auto end = raw.find('\0');
                            if (end != std::string::npos)
                                raw.resize(end);
                            int chars =
                                MultiByteToWideChar(CP_ACP, 0, raw.data(), (int)raw.size(), nullptr, 0);
                            text.resize(chars);
                            MultiByteToWideChar(CP_ACP, 0, raw.data(), (int)raw.size(), text.data(), chars);
                        }
                        auto chunk = utf8(text);
                        if (chunk.size() > 4 * 1024 * 1024 - debugText.size()) {
                            outputLimitReached = true;
                            throw std::runtime_error("Debug output exceeds limit");
                        }
                        debugText += chunk;
                    }
                } else if (event.dwDebugEventCode == CREATE_PROCESS_DEBUG_EVENT) {
                    if (event.u.CreateProcessInfo.hFile)
                        CloseHandle(event.u.CreateProcessInfo.hFile);
                } else if (event.dwDebugEventCode == LOAD_DLL_DEBUG_EVENT) {
                    if (event.u.LoadDll.hFile)
                        CloseHandle(event.u.LoadDll.hFile);
                } else if (event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT) {
                    exited = true;
                    exitCode = event.u.ExitProcess.dwExitCode;
                } else if (event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT) {
                    auto code = event.u.Exception.ExceptionRecord.ExceptionCode;
                    if (!initialBreakpoint && event.u.Exception.dwFirstChance &&
                        (code == EXCEPTION_BREAKPOINT || code == 0x4000001f)) {
                        initialBreakpoint = true;
                    } else {
                        continuation.status = DBG_EXCEPTION_NOT_HANDLED;
                        if (!event.u.Exception.dwFirstChance)
                            unhandled = true;
                    }
                }
            }
        } else if (!debug && WaitForSingleObject(process.h, wait) == WAIT_OBJECT_0) {
            GetExitCodeProcess(process.h, &exitCode);
            exited = true;
        }
    }
    void kill() noexcept {
        if (!exited) {
            terminated = true;
            TerminateJobObject(job.h, 1);
            auto until = GetTickCount64() + 5000;
            while (!exited && GetTickCount64() < until)
                pump(20, false);
        }
    }
    ~Child() {
        kill();
        if (debug && !exited)
            DebugActiveProcessStop(pid);
        std::lock_guard<std::mutex> lock(processMutex);
        jobs.erase(job.h);
    }
};
std::vector<HWND> windows(Child &child, Desktop &desktop, HWND known = nullptr) {
    struct State {
        DWORD pid;
        HWND known;
        std::vector<HWND> out;
    } state{child.pid, known};
    EnumDesktopWindows(
        desktop.handle,
        [](HWND hwnd, LPARAM arg) -> BOOL {
            auto &s = *(State *)arg;
            DWORD pid = 0;
            GetWindowThreadProcessId(hwnd, &pid);
            if (pid == s.pid && (hwnd == s.known || (IsWindowVisible(hwnd) && !GetWindow(hwnd, GW_OWNER))))
                s.out.push_back(hwnd);
            return TRUE;
        },
        (LPARAM)&state);
    return state.out;
}
std::string title(HWND hwnd) {
    wchar_t buffer[4096] = {};
    GetWindowTextW(hwnd, buffer, 4096);
    return utf8(buffer);
}
void junction(const fs::path &link, const fs::path &target) {
    auto destination = workspace::resolved(target).wstring();
    require(destination.rfind(L"\\\\", 0) != 0, "UNC junction target unsupported");
    fs::create_directory(link);
    Handle directory(CreateFileW(link.c_str(), GENERIC_WRITE, 0, nullptr, OPEN_EXISTING,
                                 FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr));
    require(directory.h, "Cannot open junction");
    auto substitute = L"\\??\\" + destination;
    struct Header {
        DWORD tag;
        WORD length, reserved, subOffset, subLength, printOffset, printLength;
    };
    size_t names = (substitute.size() + 1 + destination.size() + 1) * 2;
    std::vector<unsigned char> data(sizeof(Header) + names);
    auto header = (Header *)data.data();
    header->tag = IO_REPARSE_TAG_MOUNT_POINT;
    header->length = (WORD)(8 + names);
    header->subLength = (WORD)(substitute.size() * 2);
    header->printOffset = (WORD)((substitute.size() + 1) * 2);
    header->printLength = (WORD)(destination.size() * 2);
    memcpy(data.data() + sizeof(Header), substitute.c_str(), (substitute.size() + 1) * 2);
    memcpy(data.data() + sizeof(Header) + header->printOffset, destination.c_str(),
           (destination.size() + 1) * 2);
    DWORD returned = 0;
    require(!!DeviceIoControl(directory.h, FSCTL_SET_REPARSE_POINT, data.data(), (DWORD)data.size(), nullptr,
                              0, &returned, nullptr),
            "Cannot create asset junction");
}
void cleanPrivate(const fs::path &base) {
    require(base.filename().wstring().rfind(L"xcmcp-native-", 0) == 0,
            "Refusing unrelated private IDE cleanup");
    for (auto root : {base / L"data", base})
        if (fs::is_directory(root))
            for (auto &item : fs::directory_iterator(root)) {
                auto attrs = GetFileAttributesW(item.path().c_str());
                if (attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT))
                    require(!!RemoveDirectoryW(item.path().c_str()), "Cannot unlink private IDE junction");
            }
    fs::remove_all(base);
}
J http(int port, const std::wstring &target, const J *body, const std::string &instanceId = "",
       DWORD timeout = 15000) {
    require(port > 0 && port < 65536, "Invalid private instance port");
    Internet session(WinHttpOpen(L"XC-MCP-Native/1.4", WINHTTP_ACCESS_TYPE_NO_PROXY, nullptr, nullptr, 0));
    WinHttpSetTimeouts(session.h, 1000, 1000, (int)timeout, (int)timeout);
    Internet connection(WinHttpConnect(session.h, L"127.0.0.1", (INTERNET_PORT)port, 0)),
        request(WinHttpOpenRequest(connection.h, body ? L"POST" : L"GET", target.c_str(), nullptr, nullptr,
                                   WINHTTP_DEFAULT_ACCEPT_TYPES, 0));
    DWORD disable = WINHTTP_DISABLE_REDIRECTS;
    WinHttpSetOption(request.h, WINHTTP_OPTION_DISABLE_FEATURE, &disable, sizeof(disable));
    auto headers = L"Content-Type: application/json\r\nAccept: application/json\r\n" +
                   std::wstring(instanceId.empty() ? L"" : L"X-XC-Instance: ") + wide(instanceId) +
                   (instanceId.empty() ? L"" : L"\r\n");
    auto bytes = body ? body->dump() : "";
    require(!!WinHttpSendRequest(request.h, headers.c_str(), (DWORD)headers.size(),
                                 bytes.empty() ? WINHTTP_NO_REQUEST_DATA : (void *)bytes.data(),
                                 (DWORD)bytes.size(), (DWORD)bytes.size(), 0) &&
                !!WinHttpReceiveResponse(request.h, nullptr),
            "Private IDE HTTP request failed");
    DWORD status = 0, size = sizeof(status);
    WinHttpQueryHeaders(request.h, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, nullptr, &status,
                        &size, nullptr);
    require(status == 200, "Private IDE HTTP status " + std::to_string(status));
    std::string response;
    char buffer[16384];
    DWORD got = 0;
    while (WinHttpReadData(request.h, buffer, sizeof(buffer), &got) && got) {
        response.append(buffer, got);
        require(response.size() <= 16 * 1024 * 1024, "Private IDE response exceeds size limit");
    }
    return parseJson(response);
}
struct PrivateIde {
    std::recursive_mutex access;
    fs::path base, registry, stateDirectory, project;
    Desktop desktop;
    std::unique_ptr<Child> child;
    J identity;
    std::atomic<ULONGLONG> touched{0};
    double idle = 1800;
    PrivateIde(const fs::path &installation, const fs::path &selected, const fs::path &state,
               double idleTimeout)
        : stateDirectory(state), project(selected), idle(idleTimeout) {
        wchar_t temp[32768];
        DWORD n = GetTempPathW(32768, temp);
        require(n && n < 32768, "Cannot locate temp directory");
        base = fs::path(temp) / path("xcmcp-native-" + unique());
        require(fs::create_directory(base), "Private IDE directory exists");
        try {
            fs::copy_file(installation / L"炫彩IDE.exe", base / L"炫彩IDE.exe");
            const std::set<std::string> needed = {
                "xcgui.dll",           "msdia140.dll",      "msdia140x64.dll",
                "libgcc_s_seh-1.dll",  "libgfortran-5.dll", "libquadmath-0.dll",
                "libwinpthread-1.dll", "liblapack.dll",     "libcrypto-1_1-x64.dll",
                "libssl-1_1-x64.dll",  "libcurl.dll",       "libssh2.dll",
                "openblas.dll",        "onnxruntime.dll",   "faiss.dll"};
            for (auto &item : fs::directory_iterator(installation))
                if (item.is_regular_file() && needed.count(lower(pathText(item.path().filename()))))
                    fs::copy_file(item.path(), base / item.path().filename());
            fs::create_directory(base / L"data");
            copyTree(installation / L"data/config", base / L"data/config");
            const std::set<std::string> shared = {"xc-module",  "xc-module-dev", "vc",  "template", "font",
                                                  "image",      "theme",         "svg", "xml",      "tool",
                                                  "skin_black", "skin_white",    "示例"};
            for (auto &item : fs::directory_iterator(installation / L"data")) {
                auto name = lower(pathText(item.path().filename()));
                if (item.is_directory() && shared.count(name))
                    junction(base / L"data" / item.path().filename(), item.path());
                else if (item.is_regular_file())
                    fs::copy_file(item.path(), base / L"data" / item.path().filename());
            }
            fs::create_directory(base / L"data/plug");
            fs::copy_file(pluginPath(), base / L"data/plug/plug_xcmcp.dll");
            auto configFile = base / L"data/config/config.config";
            auto config = xml(read(configFile));
            auto &projects = config.ensure("projects");
            projects.children.clear();
            projects.attrs["activate"] = pathText(project);
            Xml entry{"item"};
            entry.attrs = {{"path", pathText(project)}, {"open", "1"}};
            projects.children.push_back(entry);
            write(configFile, config.dump());
            registry = base / L"registry";
            fs::create_directory(base / L"user");
            std::map<std::wstring, std::wstring> env = {{L"XC_MCP_PORT", L"0"},
                                                        {L"XC_MCP_INSTANCE_DIR", registry.wstring()},
                                                        {L"LOCALAPPDATA", (base / L"user").wstring()},
                                                        {L"XC_IDE_ROOT", installation.wstring()}};
            child =
                std::make_unique<Child>(base / L"炫彩IDE.exe", std::vector<std::string>{pathText(project)},
                                        base, desktop, env, false);
            touched = GetTickCount64();
        } catch (...) {
            child.reset();
            cleanPrivate(base);
            throw;
        }
    }
    void ready(double seconds) {
        auto until = GetTickCount64() + (ULONGLONG)(seconds * 1000);
        while (GetTickCount64() < until) {
            child->pump(100);
            require(!child->exited, "Private IDE exited during startup");
            if (fs::is_directory(registry))
                for (auto &file : files(registry, false))
                    if (file.extension() == L".json")
                        try {
                            auto record = parseJson(read(file));
                            if (number(record, "pid") != (int)child->pid)
                                continue;
                            auto health = http(number(record, "port"), L"/health", nullptr,
                                               str(record, "instanceId"), 1000);
                            if (number(health, "pid") == (int)child->pid &&
                                !str(health, "projectFile").empty() &&
                                samePath(path(str(health, "projectFile")), project)) {
                                identity = health;
                                return;
                            }
                        } catch (const std::exception &) {
                        }
        }
        throw std::runtime_error("Private IDE startup timed out");
    }
    J invoke(const std::string &tool, const J &args = object(), DWORD timeout = 15000) {
        std::lock_guard<std::recursive_mutex> lock(access);
        child->pump(0);
        require(!child->exited, "Private IDE exited");
        touched = GetTickCount64();
        J request = object(), params = object();
        request.set("jsonrpc", std::string("2.0"));
        request.set("id", 1);
        request.set("method", std::string("tools/call"));
        params.set("name", tool);
        params.set("arguments", args);
        request.set("params", params);
        auto envelope =
            http(number(identity, "port"), L"/mcp", &request, str(identity, "instanceId"), timeout);
        require(!envelope.has("error"), envelope.dump());
        auto &result = get(envelope, "result");
        auto &content = get(result, "content").items();
        require(!content.empty(), "Private IDE returned no content");
        auto payload = parseJson(str(content[0], "text"));
        require(!flag(result, "isError"), payload.dump());
        return payload;
    }
    J state(const std::string &status) {
        std::lock_guard<std::recursive_mutex> lock(access);
        J r = object();
        child->pump(0);
        r.set("status", child->exited ? std::string("stopped") : status);
        r.set("pid", (int)child->pid);
        r.set("project", pathText(project));
        r.set("directory", pathText(stateDirectory));
        r.set("ide_root", pathText(base));
        r.set("identity", identity);
        return r;
    }
    void persist(const std::string &status) {
        if (!stateDirectory.empty())
            write(stateDirectory / L"instance.json", state(status).dump());
    }
    void close() {
        std::lock_guard<std::recursive_mutex> lock(access);
        if (!child)
            return;
        child->pump(0);
        if (child->exited)
            return;
        try {
            auto health = http(number(identity, "port"), L"/health", nullptr, str(identity, "instanceId"), 1000);
            if (number(health, "pid") == (int)child->pid && str(health, "instanceId") == str(identity, "instanceId"))
                identity = std::move(health);
        } catch (const std::exception &) {
        }
        auto posted = std::async(std::launch::async, [this] {
            ThreadDesktop selected(desktop.handle);
            HWND hwnd = (HWND)(uintptr_t)get(identity, "hwnd").asNum();
            auto candidates = windows(*child, desktop, hwnd);
            if (std::find(candidates.begin(), candidates.end(), hwnd) == candidates.end())
                hwnd = candidates.size() == 1 ? candidates.front() : nullptr;
            DWORD owner = 0;
            return hwnd && GetWindowThreadProcessId(hwnd, &owner) && owner == GetProcessId(child->process.h) &&
                   PostMessageW(hwnd, WM_CLOSE, 0, 0);
        });
        if (!posted.get()) {
            child->pump(0);
            require(child->exited, "Cannot identify or close private IDE window on its desktop");
            return;
        }
        auto until = GetTickCount64() + 15000;
        while (!child->exited && GetTickCount64() < until)
            child->pump(50);
        if (!child->exited) {
            J details;
            try {
                details = invoke("xc_get_dialogs");
            } catch (...) {
            }
            throw std::runtime_error("Private IDE did not exit normally: " + details.dump());
        }
    }
    bool expired() const {
        return GetTickCount64() - touched.load() >= (ULONGLONG)(idle * 1000);
    }
    ~PrivateIde() {
        try {
            close();
        } catch (...) {
            if (child)
                child->kill();
        }
        child.reset();
        try {
            cleanPrivate(base);
        } catch (...) {
        }
    }
};
std::map<std::string, std::shared_ptr<PrivateIde>> privateInstances;
std::condition_variable processChanged;
std::thread idleReaper;
unsigned starting = 0;
struct PrivateStart {
    PrivateStart() {
        std::lock_guard<std::mutex> lock(processMutex);
        require(!stoppingJobs, "Plugin is closing");
        ++starting;
    }
    ~PrivateStart() {
        std::lock_guard<std::mutex> lock(processMutex);
        --starting;
        processChanged.notify_all();
    }
};
void reapIdle() {
    while (true) {
        std::map<std::string, std::shared_ptr<PrivateIde>> candidates;
        {
            std::unique_lock<std::mutex> lock(processMutex);
            if (processChanged.wait_for(lock, std::chrono::milliseconds(500), [] { return stoppingJobs; }))
                return;
            for (auto &entry : privateInstances)
                if (entry.second->expired())
                    candidates.insert(entry);
        }
        for (auto &entry : candidates) {
            {
                std::lock_guard<std::mutex> lock(processMutex);
                if (stoppingJobs)
                    return;
            }
            auto &ide = entry.second;
            {
                std::unique_lock<std::recursive_mutex> lock(ide->access, std::try_to_lock);
                if (!lock || !ide->expired())
                    continue;
                try {
                    ide->close();
                    ide->persist("stopped");
                } catch (...) {
                    ide->child->kill();
                    try {
                        ide->persist("terminated");
                    } catch (...) {
                    }
                }
            }
            std::lock_guard<std::mutex> lock(processMutex);
            auto current = privateInstances.find(entry.first);
            if (current != privateInstances.end() && current->second == ide)
                privateInstances.erase(current);
        }
    }
}
J publishPrivate(const std::string &key, const std::shared_ptr<PrivateIde> &ide) {
    {
        std::lock_guard<std::mutex> lock(processMutex);
        require(!stoppingJobs, "Plugin is closing");
    }
    auto result = ide->state("running");
    auto record = ide->stateDirectory / L"instance.json";
    write(record, result.dump());
    try {
        std::lock_guard<std::mutex> lock(processMutex);
        require(!stoppingJobs, "Plugin is closing");
        if (!idleReaper.joinable())
            idleReaper = std::thread(reapIdle);
        require(privateInstances.emplace(key, ide).second, "Private IDE session directory already owned");
    } catch (...) {
        std::error_code ignored;
        fs::remove(record, ignored);
        throw;
    }
    return result;
}
fs::path defaultInstances() {
    wchar_t temp[32768];
    GetTempPathW(32768, temp);
    return fs::path(temp) / path("xc-mcp-native-sessions-" + std::to_string(GetCurrentProcessId()));
}
J parseCompiler(const std::string &output) {
    J r = object(), diagnostics = array();
    std::istringstream stream(output);
    std::vector<std::string> lines;
    std::string line;
    while (std::getline(stream, line)) {
        if (!line.empty() && line.back() == '\r')
            line.pop_back();
        lines.push_back(line);
    }
    std::regex xc("(解析|检查)错误(?::|：)\\s*(.+?)\\(([0-9]+)\\),\\s*列\\(([0-9]+)-([0-9]+)\\)"),
        cpp("^\\s*(.*?)\\s*:\\s*(fatal "
            "error|error|warning|致命错误|错误|警告)\\s+([A-Z]+[0-9]+)\\s*:\\s*(.*)$");
    int errors = 0, warnings = 0;
    for (size_t i = 0; i < lines.size(); ++i) {
        std::smatch m;
        J d = object();
        if (std::regex_search(lines[i], m, xc)) {
            d.set("file", m[2].str());
            d.set("line", std::stoi(m[3]));
            d.set("column", std::stoi(m[4]));
            d.set("message", i + 1 < lines.size() ? lines[i + 1] : lines[i]);
            d.set("severity", std::string("error"));
            ++errors;
            diagnostics.push(d);
        } else if (std::regex_search(lines[i], m, cpp)) {
            bool warning = m[2] == "warning" || m[2] == "警告";
            d.set("file", m[1].str());
            d.set("message", m[4].str());
            d.set("severity", std::string(warning ? "warning" : "error"));
            d.set("code", m[3].str());
            warning ? ++warnings : ++errors;
            diagnostics.push(d);
        }
    }
    std::regex total("错误列表:\\s*(?:共有\\(([0-9]+)\\)个错误|错误\\(([0-9]+)\\))");
    int reported = -1;
    for (std::sregex_iterator i(output.begin(), output.end(), total), end; i != end; ++i)
        reported = std::max(reported, std::stoi((*i)[1].matched ? (*i)[1].str() : (*i)[2].str()));
    errors = std::max(errors, reported);
    if (tools::codeCheckFailed(output))
        errors = std::max(errors, 1);
    bool completed = std::regex_search(output, std::regex("编译完成,\\s*耗时")),
         skipped = output.find("跳过编译") != std::string::npos,
         failed = output.find("编译失败") != std::string::npos || errors > 0,
         compiled = completed && !failed && !skipped;
    r.set("compiled", compiled);
    r.set("skipped", skipped);
    r.set("failed", failed);
    r.set("errorCount", reported >= 0 || errors > 0 ? J((double)errors) : J());
    r.set("warningCount", warnings);
    r.set("diagnostics_available", true);
    r.set("diagnostics", diagnostics);
    r.set("output", output);
    r.set("terminal", completed || failed || skipped);
    r.set("ok", compiled && reported == 0);
    return r;
}
std::string compilerOutput(PrivateIde &ide) {
    J args = object();
    args.set("tailLines", 0);
    args.set("maxChars", 1000000);
    auto output = ide.invoke("xc_get_output", args);
    auto text = str(output, "text");
    require(get(output, "text").isStr() && !flag(output, "truncated") &&
                (!text.empty() || !number(output, "length")),
            "Incomplete compiler output; cannot verify build");
    return text;
}
void updateCompiler(J &compiler, const std::string &text) {
    // Allow a failure to gain details, but not to disappear on a pane reset.
    auto snapshot = parseCompiler(text);
    if (flag(compiler, "failed")) {
        bool appended = text.rfind(str(compiler, "output"), 0) == 0;
        bool moreDetails = get(snapshot, "diagnostics").items().size() > get(compiler, "diagnostics").items().size();
        if (!flag(snapshot, "failed") || !(appended || moreDetails))
            return;
    }
    compiler = std::move(snapshot);
}
fs::path expectedExecutable(const Project &project) {
    auto vc = project.root.find("vc");
    require(vc && vc->find("setting"), "Missing compiler settings");
    auto arch = vc->attr("platform");
    require(arch == "x64" || arch == "x86", "Unknown architecture");
    const Xml *selected = nullptr;
    for (auto &c : vc->find("setting")->children)
        if (c.attr("name") == vc->attr("config")) {
            require(!selected, "Ambiguous active configuration");
            selected = c.find(arch);
        }
    require(selected, "Missing selected architecture");
    auto common = selected->find("common"), out = selected->find("out");
    auto kind = common ? common->attr("type", "exe") : "exe";
    require(kind == "exe" || kind == "应用程序(.exe)", "Build verification requires EXE output");
    auto name = out ? out->attr("name") : "", directory = out ? out->attr("out_path") : "";
    if (name.empty())
        name = pathText(project.file.stem());
    require((name + directory).find("$(") == std::string::npos &&
                (name + directory).find('%') == std::string::npos,
            "Output path contains unresolved variables");
    validName(name);
    if (lower(pathText(path(name).extension())) != ".exe")
        name += ".exe";
    if (directory.empty()) {
        auto debug = common ? common->attr("debug") : "";
        if (debug.empty())
            debug = vc->attr("config") == "调试版" ? "1" : "0";
        directory = (debug == "1" ? "Debug" : "Release") + std::string(arch == "x64" ? "64" : "");
    }
    return workspace::resolved(project.file.parent_path() / path(directory) / path(name));
}
J build(Context &c) {
    Project project(c.requireProject());
    auto expected = expectedExecutable(project);
    J r = object();
    r.set("project", project.info());
    r.set("expected_executable", pathText(expected));
    if (c.dry)
        return r;
    auto before = fs::exists(expected) ? fs::last_write_time(expected) : fs::file_time_type::min();
    auto ide = std::make_shared<PrivateIde>(c.ide, project.file, fs::path(), 1800);
    r.set("ide_pid", (int)ide->child->pid);
    J compiler = object();
    std::string failure;
    try {
        ide->ready(30);
        auto until = GetTickCount64() + 30000, stable = GetTickCount64();
        std::string previous;
        bool ready = false;
        while (GetTickCount64() < until) {
            auto text = compilerOutput(*ide);
            if (text != previous) {
                updateCompiler(compiler, text);
                previous = text;
                stable = GetTickCount64();
            }
            auto parsing = ide->invoke("xc_parse_status");
            if ((text.find("错误列表:") != std::string::npos || flag(compiler, "failed")) &&
                !flag(parsing, "parsing") &&
                GetTickCount64() - stable > 1200) {
                ready = true;
                break;
            }
            Sleep(100);
        }
        // The startup check belongs to this fresh private IDE and this project.
        const bool initialFailure = flag(compiler, "failed");
        if (!initialFailure) {
            require(ready, "Private IDE initial parsing timed out");
            compiler = object();
            J command = object();
            command.set("command", std::string("recompile"));
            ide->invoke("xc_menu_cmd", command);
        }
        auto deadline = GetTickCount64() + (ULONGLONG)number(c.args, "timeout", 240) * 1000;
        auto artifactStable = GetTickCount64(), outputStable = GetTickCount64();
        auto stamp = before;
        std::string last;
        while (!initialFailure && GetTickCount64() < deadline) {
            ide->child->pump(100);
            require(!ide->child->exited, "Compiler IDE exited");
            auto text = compilerOutput(*ide);
            if (text.rfind(previous, 0) == 0)
                text.erase(0, previous.size());
            if (text != last) {
                updateCompiler(compiler, text);
                last = text;
                outputStable = GetTickCount64();
            }
            if (flag(compiler, "terminal") && !flag(compiler, "ok") && GetTickCount64() - outputStable > 700)
                break;
            if (fs::exists(expected)) {
                auto current = fs::last_write_time(expected);
                if (current != stamp) {
                    stamp = current;
                    artifactStable = GetTickCount64();
                }
                if (current != before && GetTickCount64() - artifactStable > 2000 &&
                    GetTickCount64() - outputStable > 700 && flag(compiler, "ok")) {
                    auto pe = inspectPE(expected);
                    require(str(pe, "architecture") ==
                                (project.root.find("vc")->attr("platform") == "x64" ? "AMD64" : "x86"),
                            "Compiled PE has wrong architecture");
                    r.set("exe", pe);
                    break;
                }
            }
        }
        require(r.has("exe") || flag(compiler, "failed"),
                "Compilation did not produce a verified executable before timeout");
        ide->close();
    } catch (const std::exception &e) {
        failure = e.what();
        try {
            ide->close();
        } catch (const std::exception &closeError) {
            failure += "; " + std::string(closeError.what());
        }
    }
    r.set("ok", failure.empty() && r.has("exe") && flag(compiler, "ok"));
    if (!r.has("exe"))
        r.set("exe", J());
    r.set("compiler", compiler);
    r.set("diagnostics", get(compiler, "diagnostics"));
    if (!failure.empty())
        r.set("error", failure);
    J automation = object();
    automation.set("desktop", ide->desktop.name);
    automation.set("foreground_input", false);
    r.set("automation", automation);
    return r;
}
} // namespace
J inspectPE(const fs::path &p) {
    auto bytes = read(p, 256 * 1024 * 1024);
    require(bytes.size() >= 64 && bytes.substr(0, 2) == "MZ", "Invalid DOS header");
    uint32_t offset = 0;
    memcpy(&offset, bytes.data() + 60, 4);
    require(offset <= bytes.size() && bytes.size() - offset >= 24 &&
                bytes.compare(offset, 4, "PE\0\0", 4) == 0,
            "Invalid PE signature");
    uint16_t machine = 0;
    memcpy(&machine, bytes.data() + offset + 4, 2);
    J r = object();
    r.set("path", pathText(p));
    r.set("architecture", std::string(machine == 0x8664   ? "AMD64"
                                      : machine == 0x14c  ? "x86"
                                      : machine == 0xaa64 ? "ARM64"
                                                          : "unknown"));
    r.set("bytes", (int)bytes.size());
    r.set("sha256", digest(bytes));
    return r;
}
namespace {
const std::map<std::string, DWORD> keys = {
    {"ENTER", VK_RETURN},  {"TAB", VK_TAB},       {"BACKSPACE", VK_BACK}, {"SPACE", VK_SPACE},
    {"ESC", VK_ESCAPE},    {"ESCAPE", VK_ESCAPE}, {"LEFT", VK_LEFT},      {"RIGHT", VK_RIGHT},
    {"UP", VK_UP},         {"DOWN", VK_DOWN},     {"HOME", VK_HOME},      {"END", VK_END},
    {"DELETE", VK_DELETE}, {"PAGEUP", VK_PRIOR},  {"PAGEDOWN", VK_NEXT}};
void validateScenario(const J &scenario) {
    require(scenario.isObj() && get(scenario, "version").type() == js::NUM &&
                number(scenario, "version") == 1,
            "Scenario must be version=1");
    for (auto &p : scenario.fields())
        require(p.first == "version" || p.first == "steps" || p.first == "expected_exit_code",
                "Unknown scenario field");
    auto &steps = get(scenario, "steps");
    require(steps.isArr() && !steps.items().empty() && steps.items().size() <= 200,
            "Scenario requires 1..200 steps");
    unsigned assertions = 0;
    const std::map<std::string, std::set<std::string>> fields = {
        {"wait_window", {"title_contains"}},
        {"click", {"x", "y"}},
        {"text", {"text"}},
        {"key", {"key"}},
        {"wait", {"seconds"}},
        {"assert_debug", {"contains", "after_action"}},
        {"assert_title", {"contains"}},
        {"screenshot", {"name"}},
        {"close", {}},
        {"wait_exit", {}}};
    for (auto &step : steps.items()) {
        auto action = str(step, "action");
        auto found = fields.find(action);
        require(step.isObj() && found != fields.end(), "Unknown scenario action");
        for (auto &p : step.fields())
            require(p.first == "action" || p.first == "timeout" || found->second.count(p.first),
                    "Unknown scenario step field");
        auto timeout = get(step, "timeout").asNum(5);
        require(timeout > 0 && timeout <= 120, "Step timeout must be (0,120]");
        for (auto field : {"contains", "text", "name"})
            if (found->second.count(field)) {
                auto &value = get(step, field);
                require(value.isStr() && !value.asStr().empty() && wide(value.asStr()).size() <= 4096 &&
                            value.asStr().find('\0') == std::string::npos,
                        "Invalid scenario text");
            }
        if (action == "click")
            for (auto key : {"x", "y"})
                require(get(step, key).type() == js::NUM && get(step, key).asNum() == number(step, key) &&
                            number(step, key) >= 0 && number(step, key) < 32768,
                        "Invalid click coordinate");
        if (action == "key")
            require(keys.count(str(step, "key")), "Unsupported scenario key");
        if (action == "wait")
            require(get(step, "seconds").type() == js::NUM && get(step, "seconds").asNum() >= 0 &&
                        get(step, "seconds").asNum() <= 30,
                    "Wait must be [0,30] seconds");
        if (action == "screenshot")
            require(std::regex_match(str(step, "name"), std::regex("[A-Za-z0-9_-]{1,80}")),
                    "Invalid screenshot name");
        if (action == "assert_debug" && step.has("after_action"))
            require(get(step, "after_action").type() == js::BOOL, "after_action must be boolean");
        assertions += action == "assert_debug" || action == "assert_title";
    }
    require(assertions > 0, "Scenario requires a state assertion");
    auto last = str(steps.items().back(), "action");
    require(last == "close" || last == "wait_exit", "Scenario must end with close or wait_exit");
}
template <class T> struct Com {
    T *p = nullptr;
    ~Com() {
        if (p)
            p->Release();
    }
    T **address() {
        return &p;
    }
    T *operator->() {
        return p;
    }
};
J png(const fs::path &bmp, const fs::path &output) {
    auto bytes = read(bmp, 64 * 1024 * 1024 + 54);
    require(bytes.size() >= 54 && bytes.substr(0, 2) == "BM", "Invalid capture bitmap");
    DWORD offset = 0;
    int width = 0, height = 0;
    WORD bits = 0;
    memcpy(&offset, bytes.data() + 10, 4);
    memcpy(&width, bytes.data() + 18, 4);
    memcpy(&height, bytes.data() + 22, 4);
    memcpy(&bits, bytes.data() + 28, 2);
    require(width > 0 && width <= 8192 && height != 0 && height >= -8192 && height <= 8192 && bits == 32,
            "Unsupported capture bitmap");
    bool topDown = height < 0;
    height = abs(height);
    size_t size = (size_t)width * height * 4;
    require((size_t)width * height <= 16777216 && offset <= bytes.size() && size <= bytes.size() - offset,
            "Truncated bitmap");
    UINT stride = (UINT)width * 3;
    std::vector<BYTE> pixels((size_t)stride * height);
    double sum[3] = {}, squared[3] = {};
    for (int y = 0; y < height; ++y)
        for (int x = 0; x < width; ++x)
            for (int channel = 0; channel < 3; ++channel) {
                BYTE v = bytes[offset + ((size_t)(topDown ? y : height - 1 - y) * width + x) * 4 + channel];
                pixels[(size_t)y * stride + x * 3 + channel] = v;
                sum[channel] += v;
                squared[channel] += double(v) * v;
            }
    HRESULT init = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    require(SUCCEEDED(init) || init == RPC_E_CHANGED_MODE, "Cannot initialize imaging COM");
    bool nonblank = false;
    J means = array(), variances = array();
    double count = double(width) * height;
    for (int channel = 2; channel >= 0; --channel) {
        double mean = sum[channel] / count, variance = squared[channel] / count - mean * mean;
        means.push(J(mean));
        variances.push(J(variance));
        nonblank |= mean > 1 && variance > 1;
    }
    try {
        Com<IWICImagingFactory> factory;
        require(SUCCEEDED(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER,
                                           IID_PPV_ARGS(factory.address()))),
                "Cannot create PNG encoder");
        Com<IStream> stream;
        require(
            SUCCEEDED(SHCreateStreamOnFileEx(output.c_str(), STGM_CREATE | STGM_WRITE | STGM_SHARE_EXCLUSIVE,
                                             FILE_ATTRIBUTE_NORMAL, TRUE, nullptr, stream.address())),
            "Cannot create PNG file");
        Com<IWICBitmapEncoder> encoder;
        require(SUCCEEDED(factory->CreateEncoder(GUID_ContainerFormatPng, nullptr, encoder.address())) &&
                    SUCCEEDED(encoder->Initialize(stream.p, WICBitmapEncoderNoCache)),
                "Cannot initialize PNG encoder");
        Com<IWICBitmapFrameEncode> frame;
        Com<IPropertyBag2> options;
        require(SUCCEEDED(encoder->CreateNewFrame(frame.address(), options.address())) &&
                    SUCCEEDED(frame->Initialize(options.p)) && SUCCEEDED(frame->SetSize(width, height)),
                "Cannot create PNG frame");
        WICPixelFormatGUID format = GUID_WICPixelFormat24bppBGR;
        require(SUCCEEDED(frame->SetPixelFormat(&format)) && IsEqualGUID(format, GUID_WICPixelFormat24bppBGR),
                "PNG pixel format unavailable");
        require(SUCCEEDED(frame->WritePixels(height, stride, (UINT)pixels.size(), pixels.data())) &&
                    SUCCEEDED(frame->Commit()) && SUCCEEDED(encoder->Commit()),
                "PNG encoding failed");
    } catch (...) {
        if (SUCCEEDED(init))
            CoUninitialize();
        throw;
    }
    if (SUCCEEDED(init))
        CoUninitialize();
    J r = object();
    r.set("path", pathText(output));
    r.set("sha256", digest(read(output)));
    r.set("nonblank", nonblank);
    r.set("mean", means);
    r.set("variance", variances);
    J dimensions = array();
    dimensions.push(J(double(width)));
    dimensions.push(J(double(height)));
    r.set("size", dimensions);
    r.set("method", std::string("xcgui-native-gdi-offscreen"));
    return r;
}
struct RuntimeRequest {
    DWORD version = 1, operation = 0, sequence = 0;
    int x = 0, y = 0;
    DWORD key = 0;
    wchar_t token[33] = {}, text[4097] = {};
};
static_assert(sizeof(RuntimeRequest) == 8284, "Native automation protocol packing");
} // namespace
J runtime(Context &c) {
    auto &a = c.args;
    J scenario;
    if (a.has("scenario")) {
        auto file = path(str(a, "scenario"));
        if (file.is_relative())
            file = (c.project.empty() ? c.ide : c.project.parent_path()) / file;
        scenario = parseJson(decode(read(file, 1024 * 1024)).text);
        validateScenario(scenario);
    }
    auto exe = path(str(a, "exe"));
    if (exe.is_relative())
        exe = (c.project.empty() ? c.ide : c.project.parent_path()) / exe;
    exe = workspace::resolved(exe);
    auto artifact = inspectPE(exe);
    auto cwd = a.has("cwd") ? workspace::resolved(path(str(a, "cwd"))) : exe.parent_path();
    require(fs::is_directory(cwd), "Runtime working directory missing");
    double expected = get(scenario, "expected_exit_code").asNum(get(a, "expected_exit_code").asNum(0));
    require(expected >= 0 && expected <= MAXDWORD && floor(expected) == expected,
            "Invalid expected exit code");
    J report = object();
    report.set("exe", artifact);
    report.set("expected_exit_code", J(expected));
    if (c.dry)
        return report;
    auto directory = workspace::resolved(path(str(a, "output"))) / path("run-" + unique());
    fs::create_directories(directory);
    report.set("directory", pathText(directory));
    report.set("report", pathText(directory / L"report.json"));
    J steps = array();
    Desktop desktop;
    std::vector<std::string> args;
    for (auto &arg : get(a, "arguments").items())
        args.push_back(arg.asStr());
    std::map<std::wstring, std::wstring> env;
    if (!scenario.isNull()) {
        env[L"CLI_ANYTHING_XCIDE_TEST_TOKEN"] = wide(desktop.token);
        env[L"CLI_ANYTHING_XCIDE_TEST_DIR"] = directory.wstring();
    }
    ThreadDesktop selected(desktop.handle);
    Child child(exe, args, cwd, desktop, env, true);
    report.set("pid", (int)child.pid);
    ULONGLONG deadline = GetTickCount64() + (ULONGLONG)(get(a, "timeout").asNum(30) * 1000);
    HWND hwnd = nullptr;
    DWORD sequence = 0;
    size_t boundary = 0;
    std::string failure;
    auto remaining = [](ULONGLONG until) -> DWORD {
        auto now = GetTickCount64();
        return now < until ? (DWORD)(until - now) : 0;
    };
    auto wait = [&](const std::function<bool()> &predicate, ULONGLONG until, bool allowExit = false) {
        while (true) {
            auto budget = remaining(until);
            require(budget, "Runtime step timed out");
            child.pump(std::min<DWORD>(20, budget));
            require(remaining(until), "Runtime step timed out");
            if (predicate())
                return;
            require(allowExit || !child.exited, "Program exited before requested state");
            if (child.exited)
                Sleep(std::min<DWORD>(10, remaining(until)));
        }
    };
    auto verify = [&] {
        DWORD owner = 0;
        require(hwnd && IsWindow(hwnd) && GetWindowThreadProcessId(hwnd, &owner) && owner == child.pid,
                "Target window no longer belongs to this run");
    };
    auto send = [&](RuntimeRequest request, ULONGLONG until) {
        verify();
        request.sequence = ++sequence;
        wcscpy_s(request.token, wide(desktop.token).c_str());
        std::packaged_task<bool()> dispatch([=, handle = desktop.handle] {
            ThreadDesktop selected(handle);
            auto budget = remaining(until);
            if (!budget)
                return false;
            COPYDATASTRUCT data = {0x58435431, sizeof(request), (void *)&request};
            DWORD_PTR answer = 0;
            LRESULT ok = SendMessageTimeoutW(hwnd, WM_COPYDATA, 0, (LPARAM)&data,
                                             SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT | SMTO_BLOCK, budget, &answer);
            return ok && answer == (request.operation == 1 ? 0x58435431u : 1u);
        });
        auto result = dispatch.get_future();
        std::thread sender(std::move(dispatch));
        try {
            while (result.wait_for(std::chrono::milliseconds(0)) != std::future_status::ready) {
                auto budget = remaining(until);
                require(budget, "Runtime step timed out");
                child.pump(std::min<DWORD>(20, budget));
            }
        } catch (...) {
            child.kill();
            sender.join();
            throw;
        }
        sender.join();
        require(remaining(until), "Runtime step timed out");
        require(result.get(), "Native automation bridge rejected the request");
        return sequence;
    };
    try {
        int index = 0;
        for (auto &step : get(scenario, "steps").items()) {
            auto action = str(step, "action");
            auto until = std::min(deadline, GetTickCount64() + (ULONGLONG)(get(step, "timeout").asNum(5) * 1000));
            J row = object();
            row.set("action", action);
            row.set("index", index);
            require(GetTickCount64() < deadline, "Runtime total timeout");
            if (action == "wait_window") {
                wait(
                    [&] {
                        std::vector<HWND> matches;
                        for (auto window : windows(child, desktop))
                            if (title(window).find(str(step, "title_contains")) != std::string::npos)
                                matches.push_back(window);
                        require(matches.size() <= 1, "Multiple matching windows; specify title_contains");
                        if (matches.empty())
                            return false;
                        hwnd = matches[0];
                        return true;
                    },
                    until);
                RuntimeRequest request;
                request.operation = 1;
                send(request, until);
            } else if (action == "assert_debug") {
                auto start = flag(step, "after_action", true) ? boundary : 0;
                wait(
                    [&] {
                        return child.debugText.substr(start).find(str(step, "contains")) != std::string::npos;
                    },
                    until);
                row.set("matched", str(step, "contains"));
            } else if (action == "assert_title") {
                verify();
                wait([&] { return title(hwnd).find(str(step, "contains")) != std::string::npos; }, until);
                row.set("title", title(hwnd));
            } else if (action == "wait") {
                auto wake = GetTickCount64() + (ULONGLONG)(get(step, "seconds").asNum() * 1000);
                wait([&] { return GetTickCount64() >= wake; }, step.has("timeout") ? until : deadline);
            } else if (action == "wait_exit")
                wait([&] { return child.exited; }, until, true);
            else if (action == "close") {
                verify();
                require(!!PostMessageW(hwnd, WM_CLOSE, 0, 0), "Cannot close target window");
                wait([&] { return child.exited; }, until, true);
            } else if (action == "screenshot") {
                RuntimeRequest request;
                request.operation = 5;
                auto seq = send(request, until);
                auto name = std::to_string(index) + "-" + str(step, "name") + ".png";
                auto frame =
                    png(directory / path("capture-" + std::to_string(seq) + ".bmp"), directory / path(name));
                require(flag(frame, "nonblank"), "Screenshot is blank");
                row.set("screenshot", frame);
            } else {
                verify();
                for (unsigned i = 0; i < 16; ++i)
                    child.pump(0);
                boundary = child.debugText.size();
                RuntimeRequest request;
                if (action == "click") {
                    RECT rect = {};
                    require(!!GetClientRect(hwnd, &rect), "Cannot read target bounds");
                    request.operation = 2;
                    request.x = number(step, "x");
                    request.y = number(step, "y");
                    require(request.x < rect.right && request.y < rect.bottom, "Click outside client bounds");
                } else if (action == "text") {
                    request.operation = 3;
                    wcscpy_s(request.text, wide(str(step, "text")).c_str());
                } else {
                    request.operation = 4;
                    request.key = keys.at(str(step, "key"));
                }
                send(request, until);
                auto wake = GetTickCount64() + 150;
                wait([&] { return GetTickCount64() >= wake; }, until);
            }
            row.set("ok", true);
            steps.push(row);
            ++index;
        }
        if (scenario.isNull())
            wait([&] { return child.exited; }, deadline, true);
        require(child.exited && child.exitCode == (DWORD)expected && !child.unhandled,
                "Unexpected exit code or unhandled exception");
    } catch (const std::exception &e) {
        failure = e.what();
        child.kill();
    }
    report.set("ok", failure.empty());
    if (!failure.empty())
        report.set("error", failure);
    report.set("steps", steps);
    report.set("exit_code", J((double)child.exitCode));
    report.set("terminated", child.terminated);
    report.set("debug_output", child.debugText);
    J automation = object();
    automation.set("desktop", desktop.name);
    automation.set("foreground_input", false);
    automation.set("screen_capture", false);
    report.set("automation", automation);
    write(directory / L"report.json", report.dump());
    return report;
}
J processTool(const std::string &op, Context &c) {
    if (c.dry && (op == "build" || op.rfind("runtime_", 0) == 0 || op == "ide_call")) {
        J plan = c.args;
        plan.set("operation", op);
        if (!c.project.empty())
            plan.set("project", pathText(c.project));
        return plan;
    }
    if (op == "build")
        return build(c);
    if (op.rfind("runtime_", 0) == 0)
        return runtime(c);
    if (op == "ide_tools") {
        J r = object(), catalog = array();
        auto all = tools::list();
        for (auto &item : all.items())
            if (str(item, "name").rfind("xc_", 0) == 0)
                catalog.push(item);
        r.set("tools", catalog);
        return r;
    }
    if (op == "ide_start") {
        auto selected = c.requireProject(),
             directory = c.args.has("directory") ? workspace::resolved(path(str(c.args, "directory")))
                                                 : defaultInstances() / path(unique());
        require(!fs::exists(directory), "Private IDE session directory already exists");
        if (c.dry) {
            J r = object();
            r.set("directory", pathText(directory));
            return r;
        }
        PrivateStart startingInstance;
        require(fs::create_directories(directory), "Private IDE session directory already exists");
        auto ide =
            std::make_shared<PrivateIde>(c.ide, selected, directory, get(c.args, "idle_timeout").asNum(1800));
        ide->ready(get(c.args, "timeout").asNum(120));
        return publishPrivate(lower(pathText(directory)), ide);
    }
    if (op == "ide_list") {
        auto root = c.args.has("root") ? workspace::resolved(path(str(c.args, "root"))) : defaultInstances();
        J result = object(), items = array();
        decltype(privateInstances) snapshot;
        {
            std::lock_guard<std::mutex> lock(processMutex);
            snapshot = privateInstances;
        }
        for (auto &pair : snapshot)
            if (within(pair.second->stateDirectory, root))
                items.push(pair.second->state("running"));
        result.set("instances", items);
        result.set("count", (int)items.items().size());
        return result;
    }
    if (op == "ide_call" || op == "ide_stop") {
        auto key = lower(pathText(workspace::resolved(path(str(c.args, "instance")))));
        std::shared_ptr<PrivateIde> ide;
        {
            std::lock_guard<std::mutex> lock(processMutex);
            auto it = privateInstances.find(key);
            require(it != privateInstances.end(), "Instance is not owned by this DLL process");
            ide = it->second;
        }
        if (op == "ide_stop") {
            if (!c.dry) {
                ide->close();
                ide->persist("stopped");
                std::lock_guard<std::mutex> lock(processMutex);
                privateInstances.erase(key);
            }
            return ide->state("stopped");
        }
        require(!(c.args.has("args_json") && c.args.has("args_file")), "Use one argument source");
        J args = object();
        if (c.args.has("args_json"))
            args = parseJson(str(c.args, "args_json"));
        if (c.args.has("args_file"))
            args = parseJson(decode(read(path(str(c.args, "args_file")))).text);
        require(args.isObj(), "Tool arguments must be an object");
        if (c.dry) {
            J r = object();
            r.set("tool", str(c.args, "tool"));
            r.set("arguments", args);
            return r;
        }
        return ide->invoke(str(c.args, "tool"), args, (DWORD)(get(c.args, "timeout").asNum(15) * 1000));
    }
    if (op == "preview_recipes") {
        J r = object(), recipes = array();
        for (auto name : {"project", "executable"}) {
            J recipe = object();
            recipe.set("recipe", std::string(name));
            recipe.set("kind", std::string("capture"));
            recipes.push(recipe);
        }
        r.set("recipes", recipes);
        return r;
    }
    if (op == "preview_capture" || op == "preview_latest") {
        auto selected = c.requireProject();
        auto root = c.args.has("root_dir") ? workspace::resolved(path(str(c.args, "root_dir")))
                                           : selected.parent_path() / L".xcmcp-preview";
        auto recipe = str(c.args, "recipe", "project");
        auto indexFor = [&](const std::string &recipe) {
            return root / path(digest(lower(pathText(selected)) + "|" + recipe) + ".json");
        };
        auto index = indexFor(recipe);
        if (op == "preview_latest") {
            if (!c.args.has("recipe")) {
                auto other = indexFor("executable");
                if (fs::exists(other) &&
                    (!fs::exists(index) || fs::last_write_time(other) > fs::last_write_time(index)))
                    index = other;
            }
            require(fs::exists(index), "No preview for selected project and recipe");
            return parseJson(read(index));
        }
        Project project(selected);
        J r = object(), warnings = array(), data = project.info();
        r.set("project", data);
        std::string fingerprint = project.original + "|" + recipe;
        if (recipe == "executable") {
            J candidates = array();
            for (auto &file : files(selected.parent_path(), true, true))
                if (lower(pathText(file.extension())) == ".exe")
                    candidates.push(J(pathText(file)));
            if (candidates.items().size() == 1) {
                auto exe = inspectPE(path(candidates.items()[0].asStr()));
                r.set("exe", exe);
                fingerprint += str(exe, "sha256");
            } else {
                r.set("exe", J());
                warnings.push(J(std::string("Expected one unambiguous executable; found ") +
                                std::to_string(candidates.items().size())));
                fingerprint += candidates.dump();
            }
        }
        for (auto &file : get(data, "entrypoints").items())
            fingerprint += digest(read(selected.parent_path() / path(file.asStr())));
        auto hash = digest(fingerprint);
        if (!flag(c.args, "force") && fs::exists(index)) {
            auto cached = parseJson(read(index));
            if (str(cached, "fingerprint") == hash) {
                cached.set("cached", true);
                return cached;
            }
        }
        r.set("status", std::string(warnings.items().empty() ? "ok" : "partial"));
        r.set("warnings", warnings);
        r.set("fingerprint", hash);
        r.set("cached", false);
        r.set("bundle_id", unique());
        r.set("recipe", recipe);
        auto bundle = root / path(str(r, "bundle_id"));
        r.set("bundle_dir", pathText(bundle));
        r.set("manifest_path", pathText(bundle / L"report.json"));
        J artifacts = array(), artifact = object();
        artifact.set("path", std::string("artifacts/ide-state.json"));
        artifact.set("kind", std::string("inspection"));
        artifacts.push(artifact);
        r.set("artifacts", artifacts);
        if (!c.dry) {
            fs::create_directories(bundle / L"artifacts");
            write(bundle / L"artifacts/ide-state.json", r.dump(), false);
            write(bundle / L"report.json", r.dump(), false);
            write(index, r.dump());
        }
        return r;
    }
    throw std::runtime_error("Unknown native process operation: " + op);
}
void stopProcesses() {
    std::map<std::string, std::shared_ptr<PrivateIde>> owned;
    std::thread reaper;
    {
        std::lock_guard<std::mutex> lock(processMutex);
        stoppingJobs = true;
        for (auto job : jobs)
            TerminateJobObject(job, 1);
        owned.swap(privateInstances);
        reaper = std::move(idleReaper);
    }
    processChanged.notify_all();
    if (reaper.joinable())
        reaper.join();
    owned.clear();
    std::unique_lock<std::mutex> lock(processMutex);
    processChanged.wait(lock, [] { return starting == 0; });
}
} // namespace workspace
