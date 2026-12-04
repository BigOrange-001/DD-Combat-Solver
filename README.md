# DD Combat Solver

《暗黑地牢》Steam 单机战役的战斗路线求解器。它读取当前战况，模拟后续行动，并在游戏内显示推荐路线。

## 功能

- 推荐技能和目标，展示行动时间线、预计战损和战利品。
- 支持自动执行已确认的路线、路线续搜、回合上限和农庄分段搜索。
- 自动查找 Steam 游戏目录，支持安装在其他磁盘的 Steam 库。

## 运行 Release

下载 [DD Combat Solver beta](https://github.com/BigOrange-001/DD-Combat-Solver/releases/tag/beta) 中的 `DD-Combat-Solver.exe`。先退出游戏，再双击 EXE。程序会找到《暗黑地牢》，通过 Steam 启动游戏并载入求解器。游戏内按 F8 显示或隐藏面板。

适用 Windows x64、Steam Build `27064903`（12 月 2 日 Mod Manager 更新）和 `26437048`（同为引擎 `28385`）。需要 Microsoft Edge。EXE 自带 Python 运行环境。

## 当前源码支持

- 扩展群体技能、反击附带效果、挡伤、击杀后增益与减压，以及部分英雄和 Boss 的结算。
- 支持更多怪物换形、死亡换类和同一技能中击杀、直伤、排队效果的结算组合。
- 按战役的启用顺序读取本地和创意工坊模组。兼容皮肤、文本与物品堆叠变更，也可以读取部分自定义职业的技能和战斗效果。
- 模组存在未知效果时，面板会说明推演假设。实战与预测有分歧时，自动执行暂停，并根据当前战况重新规划。

## 从源码构建

准备 64 位 Python、Rust、MSVC x64 构建工具、Windows SDK 和 .NET 9 SDK。在仓库根目录运行以下命令。EXE 生成在 `work/release/`。

```powershell
powershell -ExecutionPolicy Bypass -File Build-Steam.ps1
powershell -ExecutionPolicy Bypass -File Build-Launcher.ps1
```
