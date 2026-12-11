#include "plug_abi.h"
#include <cstddef>
#include <cstdio>
#include <initializer_list>

static_assert(sizeof(xi::Data) == 256 && alignof(xi::Data) == 8);
static_assert(offsetof(xi::Data, type) == 0 && offsetof(xi::Data, id) == 4);
static_assert(offsetof(xi::Data, v) == 8);
static_assert(sizeof(xi::FunSet) == 8 && sizeof(HWND) == 8 && sizeof(HMODULE) == 8);
static_assert(sizeof(BOOL) == 4 && sizeof(int) == 4 && sizeof(wchar_t) == 2);

static int marker = 42;
static int callback(xi::Data* data) {
    if (data->type != 6 || data->id != 1001 || data->v[0] != (void*)0x1234) return -2;
    data->v[30] = &marker;
    return 73;
}

int wmain(int argc, wchar_t** argv) {
    if (argc != 2 && argc != 3) return 2;
    if (argc == 3 && !AddDllDirectory(argv[2])) return 5;
    HMODULE module = LoadLibraryExW(argv[1], nullptr,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    if (!module) {
        std::printf("LoadLibraryExW failed: %lu\n", GetLastError());
        return 3;
    }
    using Init = BOOL (*)(void*, HWND, int, int);
    using Exit = BOOL (*)();
    using Roundtrip = int (*)(xi::FunSet, xi::Data*);
    bool ok = true;
    for (const char* name : {"OnInitPlug", "OnPlugInit"}) {
        auto init = reinterpret_cast<Init>(GetProcAddress(module, name));
        ok = ok && init && init(reinterpret_cast<void*>(&callback), (HWND)0x121, 3, 1) == FALSE;
    }
    for (const char* name : {"OnExitPlug", "OnPlugExit"}) {
        auto exit = reinterpret_cast<Exit>(GetProcAddress(module, name));
        ok = ok && exit && exit() == TRUE;
    }
    auto roundtrip = reinterpret_cast<Roundtrip>(GetProcAddress(module, "abi_probe_roundtrip"));
    if (argc == 3) {
        using Address = const void* (*)();
        auto address = reinterpret_cast<Address>(GetProcAddress(module, "abi_probe_xcgui_address"));
        ok = ok && address && address();
    }
    xi::Data data{};
    data.type = 6;
    data.id = 1101;
    data.v[0] = (void*)0x1234;
    ok = ok && roundtrip && roundtrip(&callback, &data) == 73 && data.id == 1001 && data.v[30] == &marker;
    std::printf("Data=%zu align=%zu offsets=0,4,%zu BOOL=%zu HWND=%zu HMODULE=%zu wchar_t=%zu\n",
        sizeof(data), alignof(xi::Data), offsetof(xi::Data, v), sizeof(BOOL), sizeof(HWND), sizeof(HMODULE), sizeof(wchar_t));
    std::printf("four entries (init rejects probe), Rust/C++ callback roundtrip: %s\n", ok ? "PASS" : "FAIL");
    FreeLibrary(module);
    return ok ? 0 : 4;
}
