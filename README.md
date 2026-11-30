# DD Combat Solver

《暗黑地牢》Steam 单机战役的战斗路线求解器。

这里收录 2026 年 11 月 30 日 Steam 版的路线搜索和推荐界面源码，包括农庄分段搜索和剩余回合上限。当前为源码整理中的版本。完整构建需要战斗模型和 Steam 接入层。英雄头像和技能图标在运行时来自玩家的本地游戏安装。

- [路线搜索](sim/crates/dd-shadow/src/route_search.rs)
- [推荐界面](experiments/route_overlay/index.html)
- [搜索依赖的第三方许可](licenses/steam-search-MIT.txt)
