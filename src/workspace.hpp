#pragma once

#include "json.hpp"
#include <string>

namespace workspace {
// Native C++ workspace tools; no extracted runtime or external interpreter.
js::Value list();
std::string call(const std::string &name, const js::Value &args, bool &isError);
void shutdown();
} // namespace workspace
