# DD Combat Solver

《暗黑地牢》Steam 单机战役的战斗路线求解器。它读取当前战况，模拟后续行动，并在游戏内显示推荐路线。

## 功能

- 推荐技能和目标，展示行动时间线、预计战损和战利品。
- 支持自动执行已确认的路线、路线续搜、回合上限和农庄分段搜索。
- 自动查找 Steam 游戏目录，支持安装在其他磁盘的 Steam 库。

## 运行 Release

下载 [DD Combat Solver beta](https://github.com/BigOrange-001/DD-Combat-Solver/releases/tag/beta) 中的 `DD-Combat-Solver.exe`。先退出游戏，再双击 EXE。程序会找到《暗黑地牢》，通过 Steam 启动游戏并载入求解器。游戏内按 F8 显示或隐藏面板。

适用 Windows x64、Steam Build `26437048`（引擎 `28385`）。需要 Microsoft Edge。EXE 自带 Python 运行环境。

Steam 创意工坊兼容经检查的皮肤、色彩和加速模组，例如 Fully Lit Darkness 和 Faster Dungeon。只调整原版物品堆叠上限的模组也受支持，战利品预览和路线排序会使用修改后的上限。包含战斗规则、数值或随机流程变动的模组仍需核对，避免给出错误路线。

## 从源码构建

准备 64 位 Python、Rust、MSVC x64 构建工具、Windows SDK 和 .NET 9 SDK。在仓库根目录运行以下命令。EXE 生成在 `work/release/`。

```powershell
powershell -ExecutionPolicy Bypass -File Build-Steam.ps1
powershell -ExecutionPolicy Bypass -File Build-Launcher.ps1
```
