#include "instance.hpp"
#include "plug_abi.h"
#include "workspace.hpp"
#include "workspace_internal.hpp"
#include <iostream>

namespace {
std::string currentProject;
}
namespace xi {
HMODULE g_hSelf = nullptr;
}
namespace instance {
std::string currentProjectFile() {
    return currentProject;
}
}
namespace workspace {
J processTool(const std::string &, Context &) {
    throw std::runtime_error("Process tools are not available in this host");
}
void stopProcesses() {}
}

int wmain(int argc, wchar_t **argv) {
    if (argc > 1) {
        bool compileOnly = false;
        for (int index = 1; index < argc; ++index) {
            std::wstring argument = argv[index];
            if (argument == L"/c")
                compileOnly = true;
            if (argument.rfind(L"/I", 0) == 0 && !std::filesystem::path(argument.substr(2)).is_absolute())
                return 2;
        }
        return compileOnly ? 0 : 1;
    }
    for (std::string line; std::getline(std::cin, line);) {
        auto request = workspace::parseJson(line);
        currentProject = workspace::str(request, "current");
        bool isError = false;
        auto result = workspace::call("xcide_" + workspace::str(request, "tool"),
                                      workspace::get(request, "args"), isError);
        auto response = workspace::object();
        response.set("isError", isError);
        response.set("result", workspace::parseJson(result));
        std::cout << response.dump() << std::endl;
    }
    return 0;
}
