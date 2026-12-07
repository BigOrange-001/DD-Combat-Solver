#include <windows.h>
#include <GL/gl.h>
#include <intrin.h>
#include <cstddef>
#include <cstring>
#include "file_hash.h"

namespace {
constexpr wchar_t Tag[] = L"Local\\DDRouteHud-Steam28385-v5";
constexpr wchar_t ActionMutex[] = L"Local\\DDRouteHud-Steam28385-v5-action";
constexpr char Build[] = "f9d914ca1d7d9ad3ff4f151a46e4853e532ce1f5f109f700b0c1381a3f7e0d12";
LONG denied = 0;
HANDLE actionMutex = nullptr;
void Log(const char* message) {
    OutputDebugStringA(message);
    SetEnvironmentVariableA("DD_ROUTE_HUD_STATUS", message);
}
void Deny(const char* reason) {
    InterlockedExchange(&denied, 1);
    Log(reason);
}
#include "route_hud.h"

namespace route_hud {
template<class T> T Read(const BYTE* base, size_t offset) {
    return *reinterpret_cast<const T*>(base + offset);
}

bool PartyContains(const BYTE* root, size_t offset, const BYTE* actor) {
    const auto first = Read<uintptr_t>(root, offset), last = Read<uintptr_t>(root, offset + 8);
    if (!first || last < first || (last - first) % 8 || last - first > 32 * 8) return false;
    for (auto at = first; at < last; at += 8)
        if (*reinterpret_cast<BYTE**>(at) == actor) return true;
    return false;
}

BYTE* ActionButton(BYTE* base, ULONGLONG id, size_t vtable) {
    const auto first = Read<uintptr_t>(base, 0x2C38C48), last = Read<uintptr_t>(base, 0x2C38C50);
    if (!first || last < first || (last - first) % 0x108 || last - first > 4096 * 0x108) return nullptr;
    BYTE* match = nullptr;
    for (auto at = first; at < last; at += 0x108) {
        const auto row = reinterpret_cast<BYTE*>(at);
        if (Read<ULONGLONG>(row, 0) != id || Read<ULONGLONG>(row, 8) != 0x736b6c6c) continue;
        if (match || row[0x24] != 1 || row[0x40] != 1 ||
            Read<BYTE*>(row, 0x30) != base + vtable || !Read<BYTE*>(row, 0x38)) return nullptr;
        match = row + 0x30;
    }
    return match;
}

constexpr DWORD ItemHash(const char* text) {
    DWORD hash = 0;
    for (; *text; ++text) hash = hash * 53 + static_cast<unsigned char>(*text);
    return hash;
}

bool UseSupply(BYTE* base, BYTE* root, BYTE* actor, const NativeAction& action) {
    constexpr size_t stride = 0x5a8;
    const auto first = Read<uintptr_t>(root, 0x220), last = Read<uintptr_t>(root, 0x228);
    if (action.phase != 29 || action.target != action.actor || !first || last < first ||
        (last - first) % stride || last - first > 256 * stride || action.slot >= (last - first) / stride ||
        !action.side || action.side > 0x7fffffff || Read<DWORD>(actor, 0x1098)) return false;
    const DWORD id = static_cast<DWORD>(action.skill);
    const bool estateSupply = id == ItemHash("snake_scale") || id == ItemHash("the_blood") ||
        id == ItemHash("the_cure");
    if (action.skill != id || (!estateSupply && id != ItemHash("holy_water") && id != ItemHash("dog_treats") &&
        id != ItemHash("bandage") && id != ItemHash("antivenom"))) return false;
    const DWORD itemType = estateSupply ? ItemHash("estate") : ItemHash("supply");
    const auto item = reinterpret_cast<const BYTE*>(first + action.slot * stride);
    if (Read<DWORD>(item, 0) != action.side || Read<DWORD>(item, 0x44) != itemType ||
        Read<DWORD>(item, 0x88) != id) return false;
    const auto controller = Read<BYTE*>(base, 0x118e058);
    if (!controller) return false;
    using CanUse = bool(*)(void*, void*, DWORD, DWORD);
    if (!reinterpret_cast<CanUse>(base + 0x429060)(controller, actor, itemType, id)) return false;
    // Mirrors the Steam inventory shortcut with a physical slot and quantity of one.
    using Use = unsigned char(*)(void*, void*, void*, DWORD, int);
    reinterpret_cast<Use>(base + 0x429750)(controller, actor, root + 0x218, action.slot, 1);
    return true;  // Playback verifies inventory, RNG, and effects before acting again.
}

enum ActionResult : LONG {
    Accepted = 3,
    Rejected = 4,
    SkillUiNotReady = 5,
    BattleChanged = 6,
    SkillSlotChanged = 7,
    DispatchUnavailable = 8,
};

bool Execute(const NativeAction& action, ActionResult& failure) {
    auto base = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    auto root = Read<BYTE*>(base, 0x118E2C8);
    auto actor = reinterpret_cast<BYTE*>(action.actor);
    auto target = reinterpret_cast<BYTE*>(action.target);
    auto skill = reinterpret_cast<BYTE*>(action.skill);
    const DWORD phase = action.phase;
    if (!root || reinterpret_cast<ULONGLONG>(root) != action.root || !actor ||
        (phase != 29 && phase != 30) || Read<DWORD>(root, 0x4b20) != phase ||
        Read<DWORD>(root, 0x4938) != action.cursor || Read<DWORD>(root, 0x4940) != action.round ||
        Read<BYTE*>(root, 0x438) != actor || Read<BYTE*>(root, 0x4968) != actor ||
        Read<DWORD>(root, 0x4b90) != action.battleSeed || Read<DWORD>(base, 0x2add258) != action.rulesSeed ||
        Read<DWORD>(root, 0x5f14) != action.torch || !PartyContains(root, 8, actor) ||
        actor[0x1306] || Read<ULONGLONG>(actor, 0x8e0) != action.selected) {
        failure = BattleChanged;
        return false;
    }
    if (!Read<BYTE*>(root, 0x52c0) || root[0x4b7a] || Read<ULONGLONG>(root, 0x4b24)) {
        if (action.kind == 1) failure = SkillUiNotReady;
        return false;
    }

    using Button = void(*)(void*);
    if (action.kind == 1) {
        const auto skillAt = reinterpret_cast<BYTE*(*)(void*, DWORD)>(base + 0x5d40b0);
        const auto first = Read<uintptr_t>(actor, 0x13c8), last = Read<uintptr_t>(actor, 0x13d0);
        if (last < first || (last - first) % sizeof(DWORD) || last - first > 32 * sizeof(DWORD)) return false;
        const auto equipped = static_cast<DWORD>((last - first) / sizeof(DWORD));
        const bool move = !skill;
        const auto heroClass = Read<BYTE*>(actor, 0x1320);
        if (move && !heroClass) return false;
        const auto expected = move ? heroClass + 0xbe8 : skill;
        DWORD match = MAXDWORD;
        // The native resolver compacts skills allowed in the current mode.
        // The first movement entry immediately follows those skills.
        for (DWORD slot = 0; slot <= equipped; ++slot) {
            const auto definition = skillAt(actor, slot);
            if (definition != expected) continue;
            if (move) {
                match = slot;
                break;
            }
            if (match != MAXDWORD) {
                failure = SkillSlotChanged;
                return false;
            }
            match = slot;
        }
        if (match == MAXDWORD) {
            failure = SkillSlotChanged;
            return false;
        }
        // The original single-player skill callback dispatches through the
        // actor's Hero interface, then empties its cached target vector.
        // A route requests selection explicitly, so it cannot toggle off the skill.
        const auto getHero = Read<BYTE*(*)(void*)>(Read<BYTE*>(actor, 0), 0x20);
        const auto hero = getHero(actor);
        if (!hero) {
            failure = BattleChanged;
            return false;
        }
        using SelectSkill = void(*)(void*, DWORD, bool);
        reinterpret_cast<SelectSkill>(base + 0x5cdf70)(hero, match, true);
        const auto targets = Read<BYTE*>(hero, 0x8f0);
        if (targets != Read<BYTE*>(hero, 0x8f8)) {
            *reinterpret_cast<BYTE**>(hero + 0x8f8) = targets;
        }
        return true;
    }
    if (action.kind == 4) {
        const auto button = ActionButton(base, 0x70617373, 0xec93f8);
        // Both Hero input phases use the same pass branch. The panel index
        // is separate from the selected skill checked above.
        const DWORD ranks = Read<DWORD>(actor, 0x1088);
        if (!button || Read<int>(root, 0x4fb8) != -1 || actor[0x1ba] || actor[0x1310] ||
            (ranks != 1 && ranks != 2 && ranks != 4 && ranks != 8)) return false;
        reinterpret_cast<Button>(base + 0x71f3c0)(button);
        return Read<DWORD>(root, 0x4b20) == 34;
    }
    if (action.kind == 5) return UseSupply(base, root, actor, action);
    if (phase != 30 || action.side > 1 || !target ||
        !PartyContains(root, action.side ? 0x48d0 : 8, target) ||
        Read<BYTE*>(actor, 0x8f0) != Read<BYTE*>(actor, 0x8f8)) return false;
    if (action.kind == 2) {
        if (!skill || Read<BYTE*>(actor, 0x8e0) != skill) return false;
        // Same native Battle entries as the original friendly/hostile target callbacks.
        using Target = void(*)(void*, void*, void*, void*);
        reinterpret_cast<Target>(base + (action.side ? 0x5abae0 : 0x5ab6d0))(
            root + 0x4898, skill, actor, target);
        return Read<BYTE*>(actor, 0x8f0) != Read<BYTE*>(actor, 0x8f8);
    }
    if (action.kind == 3) {
        const auto heroClass = Read<BYTE*>(actor, 0x1320);
        if (action.side || target == actor || actor[0x1094] || target[0x1094] ||
            !heroClass || Read<BYTE*>(actor, 0x8e0) != heroClass + 0xbe8) return false;
        const auto mask = Read<DWORD>(target, 0x1088);
        if (mask != 1 && mask != 2 && mask != 4 && mask != 8) return false;
        const int rank = mask == 8 ? 3 : mask == 4 ? 2 : mask == 2 ? 1 : 0;
        using Move = void(*)(void*, void*, int, void*, bool);
        reinterpret_cast<Move>(base + 0x5b9540)(root + 0x4898, actor, rank, nullptr, false);
        return Read<DWORD>(root, 0x4b20) == 34;
    }
    return false;
}

struct PresentationWindow {
    void* caller;
    BYTE* root;
    ULONGLONG actor;
    DWORD round, cursor;
    LONGLONG start, lastPresent, frequency;
    unsigned deferred;
};
PresentationWindow batch{};

void BeginPresentationWindow(const NativeAction& action, void* caller) {
    LARGE_INTEGER now{}, frequency{};
    if (action.kind == 2 && action.side == 1 && action.slot == 1 &&
        QueryPerformanceFrequency(&frequency) && QueryPerformanceCounter(&now)) {
        batch = {caller, reinterpret_cast<BYTE*>(action.root), action.actor, action.round, action.cursor,
                 now.QuadPart, now.QuadPart, frequency.QuadPart, 0};
    }
}

bool DeferPresentation(void* caller) {
    if (!batch.root) return false;
    auto base = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    LARGE_INTEGER now{};
    // Only coalesce the normal frame-loop swap. Event polling, deferred object
    // destruction, clock updates and the next complete game tick still run.
    if (caller != batch.caller || !Enabled() || GetForegroundWindow() != window ||
        GetAsyncKeyState(VK_ESCAPE) < 0 || shared->action.targetMicros != -1 ||
        !QueryPerformanceCounter(&now) || now.QuadPart - batch.start >= batch.frequency) {
        batch = {};
        return false;
    }
    __try {
        auto root = Read<BYTE*>(base, 0x118e2c8);
        if (root != batch.root || !Read<BYTE*>(root, 0x52c0)) {
            batch = {};
            return false;
        }
        const DWORD phase = Read<DWORD>(root, 0x4b20);
        if (phase == 29 || phase == 30) {
            auto hero = Read<BYTE*>(root, 0x438);
            const DWORD cursor = Read<DWORD>(root, 0x4938);
            const DWORD round = Read<DWORD>(root, 0x4940);
            if (hero && (reinterpret_cast<ULONGLONG>(hero) != batch.actor ||
                         round != batch.round || cursor != batch.cursor) &&
                hero == Read<BYTE*>(root, 0x4968) && !Read<ULONGLONG>(root, 0x4b24) &&
                !root[0x4b7a] && PartyContains(root, 8, hero)) {
                const auto queue = Read<uintptr_t>(root, 0x48b8), end = Read<uintptr_t>(root, 0x48c0);
                if (queue && end >= queue && end - queue <= 32 * 24 && (end - queue) % 24 == 0 &&
                    cursor < (end - queue) / 24 && *reinterpret_cast<BYTE**>(queue + cursor * 24) == hero) {
                    const auto us = (now.QuadPart - batch.start) * 1000000 / batch.frequency;
                    InterlockedCompareExchange(&shared->action.targetMicros, static_cast<LONG>(us), -1);
                }
                batch = {};
                return false;
            }
            // The callback already queued this target, but phase 30 lasts
            // until the following update. A cleared queue or same-turn refusal
            // is interactive and must be presented immediately.
            if (phase != 30 || !hero || reinterpret_cast<ULONGLONG>(hero) != batch.actor ||
                round != batch.round || cursor != batch.cursor ||
                Read<BYTE*>(hero, 0x8f0) == Read<BYTE*>(hero, 0x8f8)) return false;
        }
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        batch = {};
        return false;
    }
    if (batch.deferred < 16 && (now.QuadPart - batch.lastPresent) * 1000 < batch.frequency * 40) {
        ++batch.deferred;
        return true;
    }
    batch.lastPresent = now.QuadPart;
    batch.deferred = 0;
    return false;
}

void DispatchNativeAction(void* caller) {
    if (!shared || !actionMutex || InterlockedCompareExchange(&shared->action.state, 0, 0) != 1) return;
    const DWORD locked = WaitForSingleObject(actionMutex, 0);
    if (locked != WAIT_OBJECT_0 && locked != WAIT_ABANDONED) return;
    const bool queued = locked == WAIT_OBJECT_0 && InterlockedCompareExchange(&shared->action.state, 2, 1) == 1;
    if (locked == WAIT_ABANDONED) InterlockedExchange(&shared->action.state, 4);
    ReleaseMutex(actionMutex);
    if (!queued) return;
    const auto& command = shared->action;
    ActionResult result = DispatchUnavailable;
    __try {
        const bool cancel = window && GetForegroundWindow() == window &&
            (GetAsyncKeyState(VK_ESCAPE) & 0x8000);
        if (!InterlockedCompareExchange(&denied, 0, 0) &&
            command.pid == GetCurrentProcessId() && command.expires >= GetTickCount64() &&
            window && GetWindowThreadProcessId(window, nullptr) == GetCurrentThreadId() &&
            !cancel && GetTickCount() - shared->frame.tick < 2500) {
            result = Rejected;
            batch = {};
            if (Execute(command, result)) {
                result = Accepted;
                BeginPresentationWindow(command, caller);
            }
        }
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        Deny("route HUD: native action raised an exception");
    }
    InterlockedExchange(&shared->action.state, result);
}
} // namespace route_hud

bool ConfirmImage() {
    wchar_t path[32768]{};
    const DWORD size = GetModuleFileNameW(nullptr, path, ARRAYSIZE(path));
    constexpr wchar_t suffix[] = L"\\_windows\\win64\\Darkest.exe";
    if (size < ARRAYSIZE(suffix) || size >= ARRAYSIZE(path) ||
        _wcsicmp(path + size - ARRAYSIZE(suffix) + 1, suffix)) return false;
    const auto file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE,
                                 nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (file == INVALID_HANDLE_VALUE) return false;
    char actual[65]{};
    const bool verified = file_hash::Hash(file, actual) && strcmp(actual, Build) == 0;
    CloseHandle(file);
    return verified;
}

DWORD WINAPI Attach(void*) {
    if (!ConfirmImage() || !route_hud::Configure(Tag)) return 0;
    actionMutex = OpenMutexW(SYNCHRONIZE | MUTEX_MODIFY_STATE, FALSE, ActionMutex);
    if (!actionMutex) return 0;
    auto base = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    auto dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(base);
    auto nt = reinterpret_cast<const IMAGE_NT_HEADERS64*>(base + dos->e_lfanew);
    const auto offset = nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT].VirtualAddress;
    for (auto entry = reinterpret_cast<const IMAGE_IMPORT_DESCRIPTOR*>(base + offset); entry->Name; ++entry) {
        if (_stricmp(reinterpret_cast<const char*>(base + entry->Name), "SDL2.dll") || !entry->OriginalFirstThunk)
            continue;
        auto names = reinterpret_cast<const IMAGE_THUNK_DATA64*>(base + entry->OriginalFirstThunk);
        auto slots = reinterpret_cast<IMAGE_THUNK_DATA64*>(base + entry->FirstThunk);
        for (; names->u1.AddressOfData; ++names, ++slots) {
            if (IMAGE_SNAP_BY_ORDINAL64(names->u1.Ordinal)) continue;
            auto import = reinterpret_cast<const IMAGE_IMPORT_BY_NAME*>(base + names->u1.AddressOfData);
            if (strcmp(import->Name, "SDL_GL_SwapWindow")) continue;
            auto sdl = GetModuleHandleW(L"SDL2.dll");
            auto original = sdl ? GetProcAddress(sdl, "SDL_GL_SwapWindow") : nullptr;
            if (!original || slots->u1.Function != reinterpret_cast<ULONGLONG>(original)) return 0;
            DWORD prior{}, ignored{};
            if (!VirtualProtect(slots, sizeof(*slots), PAGE_READWRITE, &prior)) return 0;
            route_hud::original = reinterpret_cast<route_hud::SwapFn>(slots->u1.Function);
            InterlockedExchangePointer(reinterpret_cast<void* volatile*>(&slots->u1.Function),
                                       reinterpret_cast<void*>(&route_hud::Swap));
            VirtualProtect(slots, sizeof(*slots), prior, &ignored);
            Log("route HUD: SDL render callback installed");
            return 0;
        }
    }
    return 0;
}
}

// Forward the title's one dbghelp import to Windows' own crash reporter.
extern "C" __declspec(dllexport) BOOL WINAPI MiniDumpWriteDump(
    HANDLE process, DWORD pid, HANDLE file, int type, void* exception, void* streams, void* callback) {
    static const auto system = [] {
        wchar_t path[MAX_PATH]{};
        const auto size = GetSystemDirectoryW(path, ARRAYSIZE(path));
        if (!size || size + 13 >= ARRAYSIZE(path)) return HMODULE{};
        wcscat_s(path, L"\\dbghelp.dll");
        return LoadLibraryExW(path, nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    }();
    static const auto write = system ? reinterpret_cast<decltype(&MiniDumpWriteDump)>(
        GetProcAddress(system, "MiniDumpWriteDump")) : nullptr;
    if (!write || write == &MiniDumpWriteDump) {
        SetLastError(ERROR_PROC_NOT_FOUND);
        return FALSE;
    }
    return write(process, pid, file, type, exception, streams, callback);
}

BOOL WINAPI DllMain(HINSTANCE self, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(self);
        if (HANDLE worker = CreateThread(nullptr, 0, &Attach, nullptr, 0, nullptr)) CloseHandle(worker);
    }
    return TRUE;
}
