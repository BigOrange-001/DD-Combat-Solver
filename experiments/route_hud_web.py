"""Render the existing route page offscreen and share frames with the game DLL."""
import base64
import ctypes as C
from ctypes import wintypes as W
from contextlib import contextmanager
from io import BytesIO
import json
import math
import mmap
import os
from pathlib import Path
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
import time
from urllib.request import urlopen

from dev_process import K

RENDERER_WRITE_BUDGET = 2_000_000_000

# The page lays out at PAGE_* CSS pixels; the shared frame holds it at ZOOM times that size.
PAGE_WIDTH, PAGE_HEIGHT, ZOOM = 760, 560, 1.5
WIDTH, HEIGHT = round(PAGE_WIDTH * ZOOM), round(PAGE_HEIGHT * ZOOM)
EVENTS = 128
HEADER = struct.Struct("<12I")
EVENT = struct.Struct("<Iiiii")
EVENT_HEAD = HEADER.size
EVENT_BASE = EVENT_HEAD + 4
PIXELS = EVENT_BASE + EVENTS * EVENT.size
FRAME_BYTES = WIDTH * HEIGHT * 4
RENDERED = PIXELS + FRAME_BYTES
ACTION = RENDERED + 4
ACTION_DATA = struct.Struct("<6Q10I")
MAP_BYTES = ACTION + 8 + ACTION_DATA.size
TICK_OFFSET = HEADER.size - 4
EDGE = Path(os.environ.get("ProgramFiles(x86)", "C:/Program Files (x86)")) / "Microsoft/Edge/Application/msedge.exe"
TAG = "Local\\DDRouteHud-Steam28385-v5"
K.CreateMutexW.argtypes = (C.c_void_p, W.BOOL, W.LPCWSTR)
K.CreateMutexW.restype = W.HANDLE
K.WaitForSingleObject.argtypes = (W.HANDLE, W.DWORD)
K.WaitForSingleObject.restype = W.DWORD
K.ReleaseMutex.argtypes = (W.HANDLE,)
K.GetTickCount64.restype = C.c_uint64


def has_game_mapping():
    open_mapping = K.OpenFileMappingW
    open_mapping.argtypes = (W.DWORD, W.BOOL, W.LPCWSTR)
    open_mapping.restype = W.HANDLE
    handle = open_mapping(4, False, TAG)
    if handle:
        K.CloseHandle(handle)
    return bool(handle)


class Page:
    def __init__(self, socket):
        self.socket = socket
        self.serial = 0

    def call(self, method, **params):
        self.serial += 1
        self.socket.send(json.dumps({"id": self.serial, "method": method, "params": params}))
        while True:
            message = json.loads(self.socket.recv())
            if message.get("id") == self.serial:
                if "error" in message:
                    raise RuntimeError(f"{method}: {message['error']['message']}")
                return message["result"]


class GameHud:
    def __init__(self, work, dependencies):
        self.work = work
        self.dependencies = str(dependencies)
        self.action_mutex = K.CreateMutexW(None, False, TAG + "-action")
        if not self.action_mutex:
            raise C.WinError(C.get_last_error())
        try:
            self.shared = mmap.mmap(-1, MAP_BYTES, tagname=TAG)
        except BaseException:
            K.CloseHandle(self.action_mutex)
            raise
        self.stop = Event()
        self.repaint = Event()
        self.thread = None
        self.failure = None
        self.frame = struct.unpack_from("<I", self.shared)[0] & ~1
        self.cursor = struct.unpack_from("<I", self.shared, EVENT_HEAD)[0]
        self.buttons = 0

    def start(self, url):
        self.thread = Thread(target=self.run, args=(url,), daemon=True)
        self.thread.start()

    def rendered(self):
        return struct.unpack_from("<I", self.shared, RENDERED)[0] != 0

    def action_state(self):
        return struct.unpack_from("<I", self.shared, ACTION)[0]

    def target_duration_ms(self):
        microseconds, = struct.unpack_from("<I", self.shared, ACTION + 4)
        return microseconds / 1000 if 0 < microseconds < 0xffffffff else None

    @contextmanager
    def lock_action(self):
        result = K.WaitForSingleObject(self.action_mutex, 200)
        if result not in (0, 128):
            raise ValueError("无法同步游戏操作队列。")
        try:
            if result == 128:
                struct.pack_into("<I", self.shared, ACTION, 0)
            yield
        finally:
            K.ReleaseMutex(self.action_mutex)

    def cancel_action(self):
        with self.lock_action():
            struct.pack_into("<I", self.shared, ACTION + 4, 0)
            if self.action_state() == 1:
                struct.pack_into("<I", self.shared, ACTION, 0)

    def submit_action(self, *data):
        with self.lock_action():
            if self.action_state() in (1, 2):
                raise ValueError("已有一项游戏操作等待处理。")
            # The spare action word also cancels any previous presentation window.
            armed = data[6] == 2 and data[-2:] == (1, 1)
            struct.pack_into("<I", self.shared, ACTION + 4, 0xffffffff if armed else 0)
            ACTION_DATA.pack_into(self.shared, ACTION + 8, K.GetTickCount64() + 1500, *data)
            struct.pack_into("<I", self.shared, ACTION, 1)

    def close(self):
        self.cancel_action()
        self.stop.set()
        self.repaint.set()
        if self.thread:
            self.thread.join()
        self.shared.close()
        K.CloseHandle(self.action_mutex)

    def run(self, url):
        for attempt in range(3):
            try:
                self.render(url)
                return
            except Exception as error:
                if self.stop.is_set():
                    return
                if attempt == 2:
                    self.failure = str(error)
                    return
                print(f"游戏内渲染器正在恢复：{error}", file=sys.stderr, flush=True)
                if self.stop.wait(.3):
                    return

    def render(self, url):
        if self.dependencies not in sys.path:
            sys.path.append(self.dependencies)
        from PIL import Image
        from websocket import create_connection

        with TemporaryDirectory(prefix="hud-browser-", dir=self.work, ignore_cleanup_errors=True) as profile:
            command = [str(EDGE), "--headless=new", "--remote-debugging-port=0", "--no-first-run",
                       "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding",
                       "--disable-background-timer-throttling", "--disable-gpu",
                       "--disable-background-networking", "--disable-sync", "--disable-component-update",
                       "--no-default-browser-check", f"--user-data-dir={profile}", "about:blank"]
            process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                       creationflags=subprocess.CREATE_NO_WINDOW, storage_expected_bytes=RENDERER_WRITE_BUDGET,
                                       storage_defer_job_cleanup=True)
            try:
                port_file = Path(profile) / "DevToolsActivePort"
                deadline = time.monotonic() + 12
                while not port_file.exists():
                    if self.stop.wait(.1):
                        return
                    if time.monotonic() >= deadline:
                        raise RuntimeError("Edge 游戏内渲染器启动失败")
                port = int(port_file.read_text(encoding="ascii").splitlines()[0])
                with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=3) as response:
                    tab = next(item for item in json.load(response) if item["type"] == "page")
                # recv() already decodes text frames strictly in C. Avoid the
                # additional byte-by-byte Python pass over every base64 PNG.
                socket = create_connection(tab["webSocketDebuggerUrl"], timeout=3, suppress_origin=True,
                                           skip_utf8_validation=True)
                try:
                    page = Page(socket)
                    page.call("Emulation.setDeviceMetricsOverride", width=PAGE_WIDTH, height=PAGE_HEIGHT,
                              deviceScaleFactor=ZOOM, mobile=False)
                    page.call("Page.navigate", url=url + "?hud=1")
                    inputs = create_connection(tab["webSocketDebuggerUrl"], timeout=3, suppress_origin=True)
                    try:
                        self.frames(page, Image, Page(inputs))
                    finally:
                        inputs.close()
                    socket.send(json.dumps({"id": 0, "method": "Browser.close"}))
                finally:
                    socket.close()
            finally:
                try:
                    process.finish_storage(timeout=4)
                except subprocess.TimeoutExpired:
                    process._storage_job.terminate(0)
                    process.finish_storage(timeout=4)

    def pointer(self, page):
        end, = struct.unpack_from("<I", self.shared, EVENT_HEAD)
        if end == self.cursor:
            return False, False
        if end - self.cursor > EVENTS:
            self.cursor = end - EVENTS
        moved = None
        changed = interactive = False
        while self.cursor < end:
            serial = self.cursor + 1
            saved, kind, x, y, delta = EVENT.unpack_from(self.shared, EVENT_BASE + (serial % EVENTS) * EVENT.size)
            if saved == serial:
                params = {"x": x / ZOOM, "y": y / ZOOM, "buttons": self.buttons}
                if kind == 0:
                    moved = dict(params, type="mouseMoved")
                    self.cursor = serial
                    continue
                if moved is not None:
                    page.call("Input.dispatchMouseEvent", **moved)
                    moved = None
                if kind in (1, 2):
                    self.buttons = int(kind == 1)
                    params.update(type="mousePressed" if self.buttons else "mouseReleased", button="left",
                                  buttons=self.buttons, clickCount=1)
                elif kind == 3:
                    params.update(type="mouseWheel", deltaX=0, deltaY=delta)
                else:
                    self.cursor = serial
                    continue
                page.call("Input.dispatchMouseEvent", **params)
                changed = interactive = True
            self.cursor = serial
        if moved is not None:
            page.call("Input.dispatchMouseEvent", **moved)
            changed = True
        return changed, interactive

    def frames(self, page, image, inputs):
        # A PNG reply can be much larger than an input acknowledgement.
        # Keep a separate CDP channel so clicks never queue behind that reply.
        done = Event()
        failures = []

        def dispatch():
            try:
                while not done.wait(.005) and not self.stop.is_set():
                    changed, interactive = self.pointer(inputs)
                    if interactive or changed and self.buttons:
                        self.repaint.set()
            except Exception as error:
                failures.append(error)
                self.repaint.set()

        thread = Thread(target=dispatch, daemon=True)
        thread.start()
        try:
            self.capture_frames(page, image, failures)
        finally:
            done.set()
            thread.join()

    def capture_frames(self, page, image, failures):
        painted = None
        heartbeat = 0
        while not self.stop.is_set():
            notified = self.repaint.wait(.1 if painted is not None else .02)
            if notified:
                self.repaint.clear()
            if failures:
                raise failures[0]
            if self.stop.is_set():
                break
            now = time.monotonic()
            if painted is not None and now >= heartbeat:
                struct.pack_into("<I", self.shared, TICK_OFFSET, K.GetTickCount64() & 0xffffffff)
                heartbeat = now + .25
            if not notified and painted is not None:
                continue
            state = page.call("Runtime.evaluate", returnByValue=True, expression="""(() => {
                const panel = [...document.querySelectorAll('.panel')].find(node => node.getClientRects().length);
                if (!panel || typeof window.hudRevision !== 'number') return null;
                const bounds = node => {
                    const {left,top,right,bottom} = node.getBoundingClientRect();
                    return [left,top,right,bottom].map((value, i) =>
                        Math.max(0, Math.min(i % 2 ? innerHeight : innerWidth, value)));
                };
                return [window.hudRevision, ...bounds(panel), ...bounds(panel.querySelector('.hud-grip'))];
            })()""")["result"].get("value")
            if not state:
                continue
            revision, *bounds = state
            if revision == painted:
                continue
            # Capture only the visible panel plus its frame. Even CSS sizes
            # yield integral pixel edges at 1.5x. Keep the shared ABI fixed.
            width = min(PAGE_WIDTH, math.ceil((bounds[2] + 12) / 2) * 2)
            height = min(PAGE_HEIGHT, math.ceil((bounds[3] + 12) / 2) * 2)
            options = {}
            if (width, height) != (PAGE_WIDTH, PAGE_HEIGHT):
                options = dict(clip=dict(x=0, y=0, width=width, height=height, scale=1),
                               captureBeyondViewport=False)
            for attempt in range(2):
                if painted is None or attempt:
                    # Navigation can reset the override before the first HUD frame.
                    page.call("Emulation.setDefaultBackgroundColorOverride", color={"r": 0, "g": 0, "b": 0, "a": 0})
                capture = page.call("Page.captureScreenshot", format="png", fromSurface=True,
                                    optimizeForSpeed=True, **options)
                with image.open(BytesIO(base64.b64decode(capture["data"]))) as png:
                    if png.size != (round(width * ZOOM), round(height * ZOOM)):
                        raise RuntimeError(f"游戏内面板渲染尺寸不符 {png.size}")
                    if png.mode == "RGBA":
                        if png.size == (WIDTH, HEIGHT):
                            pixels = png.tobytes()
                        else:
                            canvas = image.new("RGBA", (WIDTH, HEIGHT))
                            canvas.paste(png, (0, 0))
                            pixels = canvas.tobytes()
                        break
            else:
                raise RuntimeError("游戏内面板渲染未保留透明通道")
            tick = K.GetTickCount64() & 0xffffffff
            # Panel and grip rectangles go to the DLL in frame pixels: round left/top down, right/bottom up.
            frame_bounds = [math.floor(v * ZOOM) if i % 4 < 2 else math.ceil(v * ZOOM) for i, v in enumerate(bounds)]
            HEADER.pack_into(self.shared, 0, self.frame + 1, WIDTH, HEIGHT, *frame_bounds, tick)
            self.shared[PIXELS:RENDERED] = pixels
            self.frame += 2
            struct.pack_into("<I", self.shared, 0, self.frame)
            painted = revision
