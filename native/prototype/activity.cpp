#include "desk.h"

namespace cooldex {
namespace {
std::string describe_changes(const Json& changes) {
    std::string text;
    for (const auto& change : changes) {
        const auto& kind = change.at("kind");
        if (!text.empty()) text += "\n\n";
        text += kind.at("type").get<std::string>() + "  " + change.at("path").get<std::string>();
        if (kind.contains("move_path") && kind.at("move_path").is_string())
            text += " → " + kind.at("move_path").get<std::string>();
        text += "\n" + change.at("diff").get<std::string>();
    }
    return text;
}

std::string outcome(const Json& item) {
    const auto& status = item.at("status");
    if (status == "failed") return "Falhou";
    if (status == "declined") return "Recusado";
    if (status != "completed") return "Sem confirmação";
    return "Concluído";
}
} // namespace

void Desk::settle_unfinished_tools() {
    for (const auto& id : active_tools) {
        auto index = tools.at(id);
        current_thread().entries[index].status = "Sem confirmação";
        touch(index);
    }
    active_tools.clear();
}

void Desk::tool_event(const Json& frame) {
    const auto& method = frame.at("method");
    const auto& params = frame.at("params");
    auto& c = current_thread();
    if (method == "item/commandExecution/outputDelta" || method == "item/fileChange/patchUpdated") {
        const auto& id = params.at("itemId").get_ref<const std::string&>();
        if (!active_tools.contains(id)) return;
        auto index = tools.at(id);
        auto& entry = c.entries[index];
        if (method == "item/commandExecution/outputDelta" && entry.role == "command") {
            entry.text += params.at("delta").get_ref<const std::string&>();
            touch(index);
        } else if (method == "item/fileChange/patchUpdated" && entry.role == "file") {
            entry.text = describe_changes(params.at("changes"));
            touch(index, true);
        }
        return;
    }

    const auto& item = params.at("item");
    const auto& kind = item.at("type");
    const bool done = method == "item/completed";
    if (kind == "contextCompaction") {
        const auto& id = item.at("id").get_ref<const std::string&>();
        if (done) compacting.erase(id);
        else compacting.insert(id);
        return;
    }
    if (kind != "commandExecution" && kind != "fileChange") return;
    const auto& id = item.at("id").get_ref<const std::string&>();
    auto [pos, inserted] = tools.emplace(id, c.entries.size());
    if (!inserted && (!done || !active_tools.contains(id))) return;
    if (inserted) add({kind == "fileChange" ? "file" : "command", "", "Em aberto"});
    auto& entry = c.entries[pos->second];
    if (kind == "fileChange") {
        entry.text = describe_changes(item.at("changes"));
    } else if (inserted || (item.contains("aggregatedOutput") && item.at("aggregatedOutput").is_string())) {
        entry.text = item.at("cwd").get<std::string>() + "\n$ " + item.at("command").get<std::string>() + "\n";
        if (item.contains("aggregatedOutput") && item.at("aggregatedOutput").is_string())
            entry.text += item.at("aggregatedOutput").get_ref<const std::string&>();
    }
    if (done) {
        active_tools.erase(id);
        entry.status = outcome(item);
        if (item.contains("exitCode") && item.at("exitCode").is_number_integer())
            entry.status += " · saída " + item.at("exitCode").dump();
    } else {
        active_tools.insert(id);
    }
    touch(pos->second, !inserted);
}
} // namespace cooldex
