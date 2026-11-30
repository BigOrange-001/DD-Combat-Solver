# DD Combat Solver

《暗黑地牢》Steam 单机战役的战斗路线求解器，提供当前战况的路线推荐、行动时间线和预计战损，也可在游戏内面板中执行已确认的战斗路线。此版支持 Windows x64、Steam Build `26437048`、引擎 `28385`。

## 运行预编译版

1. 从 GitHub Releases 下载并解压 `DD-Combat-Solver-Steam-Windows-x64.zip`。保留解压后的目录结构。
2. 安装 64 位 Python 3.12 或更新版本。在解压目录执行 `python -m pip install -r requirements.txt`。游戏内面板还需要 Microsoft Edge。外置面板使用 .NET 9 Desktop Runtime 和 Microsoft Edge WebView2 Runtime。
3. 游戏内面板用 `Start-InGame.cmd`。先退出游戏，启动后选 Steam 库里的 `DarkestDungeon` 目录。进游戏后可用 F8 切换面板显隐。外置面板用 `Start-Steam.cmd`，先启动游戏再运行脚本。

安装检查可以运行 `Start-InGame.cmd --check --game-dir "<Steam 游戏目录>"`。需要手动指定存档槽时，用 `--profile-dir "<包含 persist.game.json 的目录>"`。游戏文件和资源直接从本机 Steam 安装读取。

## 从源码构建

在 Windows x64 上安装 Rust 工具链（支持 Rust 2024 edition）、MSVC x64 C++ 构建工具、Windows SDK、.NET 9 SDK 和 Python。运行 `powershell -ExecutionPolicy Bypass -File Build-Steam.ps1`。生成的求解器与外置面板位于 `work/task012/steam-overlay/`，游戏内面板 DLL 位于 `work/task012/steam-hud/`。然后按上面的步骤启动。

预编译包包含已构建的 Rust 求解器、游戏内面板 DLL 和外置面板组件。Python 启动器和界面以源码形式运行。构建与运行依赖见 `requirements.txt`、`sim/Cargo.lock` 和外置面板项目文件。

[第三方许可](THIRD_PARTY_NOTICES.md)
