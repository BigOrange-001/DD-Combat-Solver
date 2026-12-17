// Shared by the development and Steam-only render shims.
namespace route_hud {
using SwapFn = void(*)(void*);
SwapFn original = nullptr;
// The page lays out at 760x560 CSS pixels and is captured at 1.5x, so the panel reads larger in game.
constexpr int Width = 1140, Height = 840, Events = 128, Margin = 12;
struct PointerEvent { LONG serial; int kind, x, y, delta; };
struct Frame { LONG sequence; int width, height; RECT panel, grip; DWORD tick; };
struct NativeAction {
    LONG state;
    LONG targetMicros;  // -1 while armed, positive on the next verified hero input.
    ULONGLONG expires, root, actor, target, skill, selected;
    DWORD pid, kind, phase, round, cursor, battleSeed, rulesSeed, torch, slot, side;
};
struct Feed {
    Frame frame;
    LONG eventSequence;
    PointerEvent events[Events];
    unsigned char rgba[Width * Height * 4];
    LONG renderedSequence;
    NativeAction action;
};
static_assert(sizeof(Frame) == 48 && offsetof(Feed, rgba) == 2612);
static_assert(offsetof(Feed, action) == 3833016 && sizeof(NativeAction) == 96);
void DispatchNativeAction(void* caller);
bool DeferPresentation(void* caller);
Feed* shared = nullptr;
HANDLE mapping = nullptr;
Frame displayed{};
HWND window = nullptr;
WNDPROC gameProcedure = nullptr;
HDC drawable = nullptr;
HGLRC gameContext = nullptr, hudContext = nullptr;
GLuint texture = 0;
float scale = 1;
float zoom = 1, dragZoom = 1;
POINT resizeOrigin{};
POINT preferred{Margin, Margin}, position{Margin, Margin}, dragOffset{};
constexpr wchar_t LayoutKey[] = L"Software\\DDCombatSolver\\SteamHUD";
constexpr wchar_t OriginValue[] = L"ClientOrigin";
constexpr wchar_t ZoomValue[] = L"PanelZoom";
enum class Capture { None, Page, Panel, Resize };
Capture capture = Capture::None;
bool shown = true, toggleHeld = false, hadHover = false;
bool reported = false;
unsigned char staging[Width * Height * 4];

bool Configure(const wchar_t* tag) {
    const auto handle = OpenFileMappingW(FILE_MAP_WRITE, FALSE, tag);
    if (!handle) return false;
    shared = static_cast<Feed*>(MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, sizeof(Feed)));
    if (shared) {
        mapping = handle;
        POINT saved{};
        DWORD bytes = sizeof(saved);
        if (RegGetValueW(HKEY_CURRENT_USER, LayoutKey, OriginValue, RRF_RT_REG_BINARY,
                         nullptr, &saved, &bytes) == ERROR_SUCCESS && bytes == sizeof(saved) &&
            saved.x >= 0 && saved.y >= 0 && saved.x <= 32767 && saved.y <= 32767) {
            preferred = saved;
        }
        DWORD percent = 100;
        bytes = sizeof(percent);
        if (RegGetValueW(HKEY_CURRENT_USER, LayoutKey, ZoomValue, RRF_RT_REG_DWORD,
                         nullptr, &percent, &bytes) == ERROR_SUCCESS && percent >= 55 && percent <= 160)
            zoom = static_cast<float>(percent) / 100.0f;
    } else CloseHandle(handle);
    return shared != nullptr;
}

bool Enabled() {
    return shared && shown && displayed.sequence && GetTickCount() - shared->frame.tick < 2500 &&
        !InterlockedCompareExchange(&denied, 0, 0);
}

void Post(int kind, POINT point, int delta = 0) {
    const auto next = shared->eventSequence + 1;
    auto& event = shared->events[static_cast<unsigned>(next) % Events];
    event = {next, kind, point.x, point.y, delta};
    InterlockedExchange(&shared->eventSequence, next);
}

POINT BoundOrigin(POINT desired, const RECT& client, const RECT& panel, float factor) {
    const auto right = static_cast<LONG>(static_cast<float>(panel.right) * factor + 0.999f);
    const auto bottom = static_cast<LONG>(static_cast<float>(panel.bottom) * factor + 0.999f);
    return {max(0L, min(desired.x, client.right - right)), max(0L, min(desired.y, client.bottom - bottom))};
}

POINT PagePoint(POINT client) {
    return {static_cast<LONG>(static_cast<float>(client.x - position.x) / scale),
            static_cast<LONG>(static_cast<float>(client.y - position.y) / scale)};
}

// Only the compact and expanded pages have a grip. The mini page is at
// most 600 CSS px (900 frame pixels). Scale the existing texture locally:
// dragging never waits on the browser or changes hit-test coordinates.
bool ResizeGrip(POINT point) {
    const RECT& panel = displayed.panel;
    return panel.right - panel.left > 900 && PtInRect(&panel, point) &&
           point.x >= panel.right - 28 && point.y >= panel.bottom - 28;
}

void SaveZoom() {
    const DWORD percent = static_cast<DWORD>(zoom * 100.0f + 0.5f);
    RegSetKeyValueW(HKEY_CURRENT_USER, LayoutKey, ZoomValue, REG_DWORD,
                    &percent, sizeof(percent));
}

void ReleasePointer(HWND hwnd, POINT point) {
    const auto previous = capture;
    capture = Capture::None;
    if (GetCapture() == hwnd) ReleaseCapture();
    if (previous == Capture::Page) Post(2, point);
    if (previous == Capture::Resize) SaveZoom();
    if (previous == Capture::Panel) {
        RegSetKeyValueW(HKEY_CURRENT_USER, LayoutKey, OriginValue, REG_BINARY,
                       &preferred, sizeof(preferred));
    }
}

LRESULT CALLBACK Input(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam) {
    if (capture != Capture::None && (!Enabled() || message == WM_CAPTURECHANGED ||
        message == WM_CANCELMODE || message == WM_KILLFOCUS)) {
        ReleasePointer(hwnd, {-1, -1});
    }
    if (Enabled() && message == WM_SETCURSOR && LOWORD(lParam) == HTCLIENT) {
        POINT mouse{};
        const bool hover = capture == Capture::None && GetCursorPos(&mouse) && ScreenToClient(hwnd, &mouse);
        if (capture == Capture::Resize || (hover && ResizeGrip(PagePoint(mouse)))) {
            SetCursor(LoadCursor(nullptr, IDC_SIZENWSE));
            return TRUE;
        }
        if (capture == Capture::Panel || (hover && PtInRect(&displayed.grip, PagePoint(mouse)))) {
            SetCursor(LoadCursor(nullptr, IDC_SIZEALL));
            return TRUE;
        }
    }
    if (Enabled() && (message == WM_MOUSEMOVE || message == WM_LBUTTONDOWN ||
                      message == WM_LBUTTONDBLCLK || message == WM_LBUTTONUP || message == WM_MOUSEWHEEL)) {
        POINT mouse{static_cast<short>(LOWORD(lParam)), static_cast<short>(HIWORD(lParam))};
        if (message == WM_MOUSEWHEEL) ScreenToClient(hwnd, &mouse);
        const auto pt = PagePoint(mouse);
        if (capture == Capture::Resize) {
            if (message == WM_MOUSEMOVE || message == WM_LBUTTONUP) {
                const float dx = static_cast<float>(mouse.x - resizeOrigin.x);
                const float dy = static_cast<float>(mouse.y - resizeOrigin.y);
                const float width = static_cast<float>(displayed.panel.right);
                const float height = static_cast<float>(displayed.panel.bottom);
                zoom = max(0.55f, min(1.6f, dragZoom + (dx * width + dy * height) /
                    (width * width + height * height)));
            }
            if (message == WM_LBUTTONUP) ReleasePointer(hwnd, pt);
            return 0;
        }
        if (capture == Capture::Panel) {
            if (message == WM_MOUSEMOVE || message == WM_LBUTTONUP) {
                RECT client{};
                if (GetClientRect(hwnd, &client)) {
                    preferred = BoundOrigin({mouse.x - dragOffset.x, mouse.y - dragOffset.y},
                                            client, displayed.panel, scale);
                }
            }
            if (message == WM_LBUTTONUP) ReleasePointer(hwnd, pt);
            return 0;
        }
        const bool inside = PtInRect(&displayed.panel, pt) != FALSE;
        if (message == WM_MOUSEMOVE) {
            if (inside || capture == Capture::Page || hadHover) Post(0, pt);
            hadHover = inside;
        } else if ((message == WM_LBUTTONDOWN || message == WM_LBUTTONDBLCLK) && inside) {
            if (ResizeGrip(pt)) {
                capture = Capture::Resize;
                resizeOrigin = mouse;
                dragZoom = scale;
            } else if (PtInRect(&displayed.grip, pt)) {
                capture = Capture::Panel;
                dragOffset = {mouse.x - position.x, mouse.y - position.y};
            } else {
                capture = Capture::Page;
                Post(1, pt);
            }
            SetCapture(hwnd);
            return 0;
        } else if (message == WM_LBUTTONUP && capture == Capture::Page) {
            ReleasePointer(hwnd, pt);
            return 0;
        } else if (message == WM_MOUSEWHEEL && inside) {
            if (wParam & MK_CONTROL) {
                zoom = max(0.55f, min(1.6f, scale + (GET_WHEEL_DELTA_WPARAM(wParam) > 0 ? 0.05f : -0.05f)));
                SaveZoom();
                return 0;
            }
            Post(3, pt, -static_cast<short>(HIWORD(wParam)));
            return 0;
        }
    }
    return CallWindowProcW(gameProcedure, hwnd, message, wParam, lParam);
}

bool CopyFrame(Frame& frame) {
    const auto sequence = InterlockedCompareExchange(&shared->frame.sequence, 0, 0);
    if (sequence <= 0 || (sequence & 1) || sequence == displayed.sequence) return false;
    memcpy(&frame, &shared->frame, sizeof(frame));
    if (frame.width != Width || frame.height != Height) return false;
    memcpy(staging, shared->rgba, sizeof(staging));
    return sequence == InterlockedCompareExchange(&shared->frame.sequence, 0, 0);
}

void Draw() {
    if (!shared || InterlockedCompareExchange(&denied, 0, 0)) return;
    const HDC dc = wglGetCurrentDC();
    const HGLRC context = wglGetCurrentContext();
    if (!dc || !context) return;
    const HWND hwnd = WindowFromDC(dc);
    RECT client{};
    if (!hwnd || !GetClientRect(hwnd, &client) || client.right < 80 || client.bottom < 80) return;
    if (GetForegroundWindow() == hwnd) {
        const bool pressed = (GetAsyncKeyState(VK_F8) & 0x8000) != 0;
        if (pressed && !toggleHeld) {
            shown = !shown;
            if (!shown && capture != Capture::None) ReleasePointer(hwnd, {-1, -1});
        }
        toggleHeld = pressed;
    } else toggleHeld = false;
    if (!shown || GetTickCount() - shared->frame.tick >= 2500) return;
    if (dc != drawable || context != gameContext) {
        if (hudContext) wglDeleteContext(hudContext);
        hudContext = wglCreateContext(dc);
        drawable = dc;
        gameContext = context;
        texture = 0;
        displayed = {};
    }
    Frame frame{};
    const bool fresh = CopyFrame(frame);
    if (!fresh && !Enabled()) return;
    if (!hudContext || !wglMakeCurrent(dc, hudContext)) return;
    if (fresh) {
        const bool allocate = !texture;
        if (allocate) glGenTextures(1, &texture);
        glBindTexture(GL_TEXTURE_2D, texture);
        if (allocate) {
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, Width, Height, 0, GL_RGBA, GL_UNSIGNED_BYTE, staging);
        } else {
            glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, Width, Height, GL_RGBA, GL_UNSIGNED_BYTE, staging);
        }
        if (glGetError() == GL_NO_ERROR) displayed = frame;
    }
    if (Enabled()) {
        scale = min(zoom, min(static_cast<float>(client.right - 2 * Margin) / Width,
                              static_cast<float>(client.bottom - 2 * Margin) / Height));
        position = BoundOrigin(preferred, client, displayed.panel, scale);
        const auto left = static_cast<GLfloat>(position.x), top = static_cast<GLfloat>(position.y);
        const GLfloat right = left + Width * scale, bottom = top + Height * scale;
        glDrawBuffer(GL_BACK);
        glViewport(0, 0, client.right, client.bottom);
        glMatrixMode(GL_PROJECTION);
        glLoadIdentity();
        glOrtho(0, client.right, client.bottom, 0, -1, 1);
        glMatrixMode(GL_MODELVIEW);
        glLoadIdentity();
        glEnable(GL_BLEND);
        glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        glEnable(GL_TEXTURE_2D);
        glBegin(GL_QUADS);
        glTexCoord2i(0, 0); glVertex2f(left, top);
        glTexCoord2i(1, 0); glVertex2f(right, top);
        glTexCoord2i(1, 1); glVertex2f(right, bottom);
        glTexCoord2i(0, 1); glVertex2f(left, bottom);
        glEnd();
        glFlush();
        if (fresh && glGetError() == GL_NO_ERROR) {
            InterlockedExchange(&shared->renderedSequence, displayed.sequence);
            if (!reported) {
                Log("route HUD: web panel texture rendered in OpenGL game frame");
                reported = true;
            }
        }
    }
    if (!wglMakeCurrent(dc, context)) {
        Deny("route HUD could not restore the game GL context");
        return;
    }
    if (!window && Enabled()) {
        gameProcedure = reinterpret_cast<WNDPROC>(SetWindowLongPtrW(hwnd, GWLP_WNDPROC, reinterpret_cast<LONG_PTR>(&Input)));
        if (gameProcedure) window = hwnd;
    }
}

void Swap(void* windowArgument) {
    void* caller = _ReturnAddress();
    // Pick up an armed target before a potentially blocking buffer swap.
    if (shared && shared->action.state == 1 && shared->action.targetMicros == -1)
        DispatchNativeAction(caller);
    if (!DeferPresentation(caller)) {
        Draw();
        original(windowArgument);
    }
    DispatchNativeAction(caller);
}
} // namespace route_hud
