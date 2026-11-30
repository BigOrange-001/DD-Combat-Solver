"""Double-click entry point for the Windows Steam release."""
import ctypes
import subprocess
import sys

from steam_route_overlay import main


def launch():
    if getattr(sys, "frozen", False):
        ctypes.windll.kernel32.SetDllDirectoryW(None)
    try:
        return main(["--in-game", *sys.argv[1:]])
    except KeyboardInterrupt:
        return 0
    except (OSError, ValueError, RuntimeError, KeyError, ImportError, subprocess.SubprocessError) as error:
        message = str(error)
        print(message, file=sys.stderr, flush=True)
        if "--check" not in sys.argv[1:]:
            ctypes.windll.user32.MessageBoxW(None, message, "DD Combat Solver", 0x10)
        return 1


if __name__ == "__main__":
    raise SystemExit(launch())
