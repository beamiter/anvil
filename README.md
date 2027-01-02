# anvil

新版 Shared Eva 默认启用，由 JWM 随图形会话启动共享协调器。Anvil、Forge、Ember、Frost 和已启用共享模式的 Aether 连接同一协调器。设置 `eva_companion_enabled = false` 并重启窗口可关闭。旧本地 Organism 仅在显式关闭 Shared Eva 后使用。

想遛一遛 Eva？点右上角的 **Eva**，勾选 **Follow mouse**，关掉面板后在本地终端里移动鼠标。无需按住鼠标键。Eva 会追到光标旁，靠近边缘时会换边。移出终端区或取消勾选就恢复平常的显示方式。开关只在当前窗口生效，默认关闭，不影响跨窗口跟随。静态或系统减少动画时，位置直接更新。

常驻角色会根据可用空间切换 40×22、16×6 和 9×4 三档尺寸。缩放时保留当前动作，最小一档也能完整显示任务标记。连接支持任务状态标记的协调器后，Eva 会用 `RUN`、`REVIEW?`、`FAIL`、`OK` 区分当前任务的运行、待审阅、失败和短暂成功反馈。运行中的点不代表完成进度。等待审阅时 Eva 会睁大眼睛。任务失败后，雨点会停，失败标记会保留到状态变化。旧版协调器仍可显示普通姿势。任务结果出现时，Eva 会尽量保持原来的位置和尺寸。遇到输入区或其他控件时，优先让出空间。

Eva 工作卡以两列按钮提供十段全屏 ASCII 动画。面板与工作区侧栏配色一致，系统开启高对比度时保留原生控件配色。选 **Paper plane** 看 Eva 追着纸飞机转头，选 **Rain shelter** 看它撑伞躲雨。按 **Esc** 可提前返回。舞台会随窗口大小切换布局。播放中开启减少动态效果会停在当前姿势，到时自动退出。表演使用当前皮肤，不会发送对话或运行命令。

在 Eva 工作卡的记忆管理区为当前终端指定项目后，打开 **Project plans** 可编写和审阅依赖计划。就绪节点可绑定已审阅的建议，收到绑定回执后再批准任务草稿，由工作区队列控制后续启动。通过 **Transfer plan control** 可让同项目的另一已连接窗格认领计划，原任务和验证回执随计划保留。

anvil is an experimental Linux terminal emulator built with Rust, GTK 4,
libadwaita, Relm4, and the shared jterm runtime. It can act as a conventional
terminal or turn completed commands into navigable blocks with their command,
output, exit status, duration, and working directory.

The project is currently at version `0.2.0`. Treat it as an early-stage daily
driver: keep backups of important configuration and do not rely on session
restoration as the only copy of work in progress.

## 用手机操作终端

Linux 下使用带有 `terminal` 子命令的 `jwm-remote`。在可信 Wi-Fi 内用同一用户启动共享，手机扫码并输入 8 位配对码，即可查看已打开的 Anvil 标签。

```bash
jwm-remote terminal serve --apps anvil --allow-lan
```

新版手机页面在只读时可点顶部放大镜暂停并查找画面，关闭查找即可恢复实时输出。启用输入后，点键盘按钮可固定方向与翻页键，输入框上方会显示草稿的 UTF-8 字节数。连接恢复后请重新核对目标。

需要操作时加 `--allow-input`，再在手机上核对目标并启用输入。输入直接送到选中的终端，可能以当前用户身份执行命令。电脑按 Ctrl+C 停止共享。敏感会话可用 `JTERM_REMOTE=off anvil` 单独启动。跨网络或跨机器使用请看[五终端公网中继与手机配对](https://github.com/beamiter/jwm/blob/HEAD/docs/terminal-remote.zh-CN.md)。

## 跨终端共享一个标签

Linux 上需要支持 `terminal session` 的 `jwm-remote`。如果本机已运行五终端手机服务，可以直接使用。否则，在一个单独的终端运行 `jwm-remote terminal session serve`。要允许协作者输入，启动服务时加 `--allow-input`。

1. 右键单击要共享的 Anvil 标签，选 **Share to Pool / Manage…**。分屏时只共享选中的窗格。核对预览，选 `1` 只读、`2` 提案或 `3` 编辑。编辑允许以你的账户执行命令，需输入 `edit` 确认。回车接受默认会话名。
2. 在管理页点 **5 补齐**，其余四端中缺少的镜像会在本机打开。只想开 Ember 时，点 **Ember** 或输入 `ember` 并回车。也可用 ↑↓ 选择、Enter 确认。请保持源标签运行。
3. 镜像顶栏显示「直接输入」时，按键会发往源窗格。`Ctrl+O` 查看成员和按键，在信息页按 `Tab` 可切换「本地只看」，按 Esc 返回。`Ctrl+T` 申请或释放专注输入，`Ctrl+G` 切换到提案板，默认回车只发布想法。`Ctrl+Q` 仅断开当前镜像。
4. 要结束共享，在原标签重开 **Share to Pool / Manage…**，选择结束并按提示确认。单独关闭管理标签不会结束共享。

**接入共享池**　右键普通标签，选 **Probe Session Pool…**。等待配对设备响应时，可先接入本机会话。按 `/` 或 `Ctrl+F` 筛选，例如输入 `app:anvil is:free` 并回车，查找有空位的 Anvil 会话。点一行直接接入，或用 **m** 多选、**s** 核对、**o** 分窗口打开。按 **r** 刷新时保留仍可接入且来源、发布入口和权限未变的勾选。输入只发往聚焦的镜像。

**跨设备共享**　配对后，在源标签的共享预览中选 **v 公网只读**、**t 公网提案** 或 **w 公网可控**，核对设备后确认。提案权限允许讨论，不能执行命令。两端升级 `jwm-remote` 后，每条发布最多同时接入 4 个公网镜像。单独的中继邀请仍限同时接入 1 个镜像。选 **x** 撤回公网发布，保留本机共享。参见[共享池配对与多选](https://github.com/beamiter/jwm/blob/HEAD/docs/terminal-session.zh-CN.md)。

**回看画面**　镜像中按 `Ctrl+N` 回放本机暂存的最近画面，←→ 逐帧查看，按 `/` 跨帧搜索，Enter 跳到原画面的命中位置，Esc 返回实时画面。`Ctrl+F` 搜索输出，↑↓ 切换匹配行，PgUp 加载更早的历史。新版源窗格支持 Shift+← 等组合键。

**指定主笔**　镜像按 `Ctrl+O` 查看连接编号。源端在管理页选 **g** 再选 **w**，选中一位在线编辑者，核对编号后输入 `writer`。仅该连接可以向共享终端输入。主笔离开时自动暂停共享输入。在成员页选 **a** 并输入 `edit` 取消指定，保持原有暂停状态。

**管理成员**　源端管理页选 **g**，再选 **l** 锁定接入。已有连接继续工作，新连接和重连都会被拒绝。锁定后可选中单个连接并输入 `remove` 移除。在成员页选 **u** 并输入 `open` 解锁，仍有效的邀请和发布可再次使用。

要暂停镜像和 agent 输入，在源端管理主页选 **p**。选 **u** 并输入 `edit` 恢复。镜像显示「输入已恢复」后按 Ctrl+G 继续。选 **+** 可以给当前共享续时。

### 从命令行打开其余四端

在同一账户的图形桌面另开一个 shell，逐行运行。按应用、PID 和窗格号核对源标签，用列表中的窗格 ID 替换 `PANE_ID`，再用共享回执里的会话 ID 替换 `SESSION_ID`。已有共享可跳过第二行。

```bash
jwm-remote terminal session list
jwm-remote terminal session share PANE_ID --role edit --minutes 120
jwm-remote terminal session open SESSION_ID
jwm-remote terminal session status SESSION_ID
```

只有一个 Anvil 共享时也可以用 `jwm-remote terminal session open anvil`。默认跳过在线的同名终端，显示名由参与者自报。加 `--to ember` 另开一个 Ember，加 `--to all` 另开四个窗口。对照源标签的新输出确认同步，详见[核对在线成员和排列窗口](https://github.com/beamiter/jwm/blob/master/docs/terminal-session.zh-CN.md#从当前标签打开其余四端)。

## 启动与输入

打开空白 Block 终端就可以直接输入，第一条命令仍由底部的 Shell 处理。
点击 **Use this shell** 可收起欢迎区，继续使用当前终端。**Connect over SSH**
打开远程主机选择或配置提示，**New shell** 在新标签中打开终端。
可用空间不足时显示精简提示。开始输入后，引导会自动消失。

### 查找历史命令和报错位置

命令历史支持相对时间筛选，例如 `@within:24h exit:1 cargo` 查找最近 24 小时内失败的 Cargo 命令，`@older:7d` 查找七天以前完成的命令。中文可用 `近：24小时` 与 `早于：7天`，多次时间条件取交集。时间基准固定为打开本次面板的时刻，重新打开时更新。缺少结束时间或结束时间晚于打开时刻的记录不会匹配时间条件。历史行会显示相对完成时间。

在历史结果中按 `Alt+D` 复制所选命令记录的完整目录，含空格时仍保留原文。复制后面板保持打开，不回填或执行命令。当前源窗格已变化、标题私密、记录缺少目录或路径无效时，剪贴板保持原样。若 `Alt+D` 已绑定其他动作，则使用原绑定。

按 `Ctrl+Shift+L` 后，可以组合多个条件，再输入标题中的文字。例如 `panes:2+ -is:active build` 会查找标题包含 build、至少有两个窗格的其他标签。只剩一个匹配标签时，按 `Enter` 切到它的活动窗格。

- `panes:2`、`panes:2+` 和 `panes:2-4` 分别表示恰好两个、至少两个、两个至四个窗格。放大窗格时仍按完整布局计数。
- `is:pinned`、`is:marked`、`is:split`、`is:private`、`is:active` 分别匹配置顶、标记、分屏、私密标题和当前标签。`is:current` 与 `is:active` 等效。加前导 `-` 可排除条件。
- 中文可写 `状态：置顶 -状态：标记 窗格数：2+`。用 `title:is:split` 或 `标题：is:split` 查找字面标题。私密标签只匹配公开的 Private 标签文字。无效条件不会触发跳转。

循环、数字和最近标签快捷键会忽略当前标签条件，保留其余筛选，方便从当前标签切到别处。切换后，筛选列表会随新的活动标签更新。

筛选不会取消隐藏项的标记。“关闭标记标签”仍会关闭所有已标记标签。

筛选词会忽略首尾空白，标题更新后仍按相同规则匹配。查询为空、没有匹配或有多个匹配时，光标留在筛选框内。
在窄窗口中，按 `Esc` 收起侧栏并返回终端。再次打开时，筛选内容仍会保留。

在 **Files** 侧栏点放大镜，输入文件名，或用 `path:src/main.rs`、`路径：资料 夹/说明`
筛选相对于当前根目录的路径。筛选只检查已加载的项目，未展开的目录需要先展开。
在本地源码预览中，点击一行后按 `Alt+C` 或点 **Copy location**，即可复制
绝对路径和行号，例如 `/work/app/src/main.rs:42`。通过 **Find** 选中匹配项或用
`Ctrl+G` 指定列后，复制的位置还会带上列号，例如 `/work/app/src/main.rs:42:7`。
从终端打开本地文件引用时，先核对路径并点 **Read local file**，之后可用
`Ctrl+R` 重新加载。
按 `Ctrl+G` 输入 `42:7` 或 `42：7`，定位到第 42 行第 7 个 Unicode 字符。
行和列从 1 开始，制表符和宽字符各算一列。

要分享一段源码的位置，拖选多行，或按 `Ctrl+G` 输入 `12-16` 高亮第 12 到 16 行。
按 `Alt+C` 或点 **Copy range** 即可复制 `/work/app/src/main.rs:12-16`。
按 `Alt+L` 或点 **Copy lines** 可复制这几行的完整源码，保留缩进和中间的换行。
只选中一行中的几个字时，`Alt+L` 复制整行，`Ctrl+C` 只复制选中的文字。
选区在下一行行首结束时，该行不计入范围。终端里的范围引用也可以打开预览。
确认读取后，Anvil 先按完整文件名查找，仅在文件不存在时尝试去掉范围后缀。

也可以在源码中选中一行内的文字，按 `Ctrl+F` 从选中位置开始查找，按 `F3`
跳到下一处。查找内容最多 256 个字符。
在查找框里，按 `Alt+A` 切换大小写匹配，按 `Alt+W` 切换全词匹配。
当前命中仍符合条件时会保留位置。`Ctrl+Home` 和 `Ctrl+End` 分别跳到已索引的
第一处和最后一处。最多索引 4,096 处。点击某行或用 `Ctrl+G` 定位后，
`F3` 和 `Shift+F3` 会从新位置向前或向后查找。

预览图片时可以拖动平移。按 `+`、`-`，或按住 `Ctrl` 滚动鼠标滚轮，即可以当前视野
中心为基准缩放。按 `0` 让图片适应窗口。

按 `Ctrl+Shift+P` 打开命令面板，输入 `@git` 模糊查找历史。记得原文时可输入
`@=git status`，这会按时间从新到旧列出包含这段文字的命令，例如
`git status --short`。查找区分大小写，只匹配命令正文。按 `Enter` 将整条命令
填入当前终端，确认后再按一次执行。命令超出显示上限且命中位置靠后时，结果会
同时显示命令开头和匹配片段，省略处用 `…` 标出。选中历史结果后，按
`Ctrl+Shift+C` 可将完整命令复制到系统剪贴板，面板保持打开，终端输入不变。
复制前请留意命令中的敏感信息。如果已改绑或停用默认复制键，可点击 **Copy command**。
粘贴的搜索内容超过 65,530 个 UTF-8 字节时，面板会清空结果并提示缩短搜索内容。

输入 `@!` 查看最近一次已保存结果为失败的命令，用 `@!cargo` 模糊筛选。
输入 `@!=cargo test` 可在这些命令中查找连续的原文，区分大小写，且仅匹配命令正文。
同一命令只显示一次。要查看当前窗格保留的每次失败记录，在会话导出窗口中选择
**Failed commands**，检查脱敏预览后保存。中断、挂起和退出状态未知的命令会被跳过。
只需要命令和退出状态时，可勾选 **Command summary only**。导出会省去终端输出、
提示符、目录字段和时间信息。命令本身仍可能含有路径或密钥，请在分享前检查。
完整的脱敏报告不超过 64 KiB 时，按 `Alt+C` 或点 **Copy redacted export**
即可复制 JSON 或 Markdown，无需保存文件。原文模式和截断预览不提供一键复制。

同一个命令在多个项目里运行过时，可用 `@目录：项目名 cargo` 或
`@cwd:"my project" =cargo test` 查找。目录条件区分大小写，按最近一次保存的
完整工作目录做子串匹配。目录含空格时请加引号。筛选条件后的文字只匹配命令正文，
以 `=` 开头时查找区分大小写的原文。历史面板（`Ctrl+Shift+H`）里可省略 `@`。

要找某个项目中失败的测试，输入 `@目录：“我的项目” 退出码：101 =cargo test`。
两个条件可以交换顺序，各写一次，且必须匹配同一次保存的运行记录。
例如先在项目 A 失败、再在项目 B 成功，历史只会按项目 B 和退出码 0 匹配。

要按退出码排查，打开命令面板并输入 `@退出码：101 cargo`，或用
`@exit:101 =cargo test` 在命令正文中区分大小写查找原文。历史面板
（`Ctrl+Shift+H`）里可以省略 `@`。每个退出码为 0–255，使用 1 到 3 位半角数字。

要同时排查多种错误，可输入 `@退出码：1、101、126-127 =cargo`。跨块搜索的 **Exit**
和会话导出的 **Exit codes** 也接受 `1,101,126-127`。区间包含两端，重叠项只算一次。
列表最多 64 个字符，使用 `,`、`，` 或 `、` 分隔，列表中不能有空格。
输入不完整或区间颠倒时，请先修正再搜索或导出。

例如，同一条命令先返回 101，重试后返回 0，历史只会按最近保存的 `0` 匹配。
要看上次失败的输出，按 `Ctrl+Shift+G`，在 **Exit** 中填入 `101` 后按 `Enter`
回到搜索框。要导出所有返回 101 的记录，在会话导出中选 **Exit codes** 并输入
`101`。后台输出和状态未知的命令都不会匹配。

要查看同一条命令在某个项目中的运行记录，按 `Ctrl+Shift+G` 打开跨块搜索。
按 `Alt+P` 或点击 **Folder**，直接输入 `Beam Project`，按 `Enter` 回到搜索框。留空搜索框
可浏览该目录下的命令，也可输入 `cargo test` 查找命令和输出。每次执行都按当时
记录的完整工作目录匹配，区分大小写和空格。无需加引号，最多 512 个字符。
后台输出和没有目录的记录会被跳过。清空 **Folder** 可移除目录条件。

要找出耗时较长的命令，按 `Ctrl+Shift+G` 打开跨块搜索，再按 `Alt+D` 进入
**Duration**。输入 `2s` 查找至少两秒的命令，`500ms..2s` 匹配半秒到两秒，
`..1.5s` 匹配不超过一秒半的命令。按 `Enter` 回到搜索框。可同时设置退出码和
书签等条件。**Slow** 额外要求至少一秒，`Ctrl+Shift+U` 重置全部条件。

会话导出中的 **Command duration** 接受相同写法。两端都包含在范围内，纯数字
按毫秒计算。也可以写 `500毫秒..2秒` 或 `1分钟..`。仅匹配有可靠计时的前台命令。
勾选 **Command summary only** 后，导出内容会省略具体耗时和筛选的上下限。

要导出运行至少两秒、退出码为 1 或 101 的每次尝试，选择
**Exit codes and duration**，按 `Alt+E` 输入 `1,101`，再按 `Alt+D` 输入
`2s`。两项都要填。摘要会保留每条命令的实际退出码，省略筛选条件的具体值。

要按项目导出，选择 **Working directory**，按 `Alt+P` 填写目录片段。
退出码和耗时均可选，所有条件必须在同一次执行中满足。目录查询文本不会写入导出
元数据。完整原文报告会保留实际工作目录，命令或输出中也可能出现路径。

按 `Ctrl+Shift+Space` 打开快速提取，输入 `目录：src 行号：8 列号：2-4`，
可筛出 `src/lib.rs:8:2` 等带明确行列号的位置。按 `Enter` 复制原文，
按 `Shift+Enter` 将所有匹配项复制为 JSON 数组。要整理受影响的文件清单，按
`Ctrl+Shift+Enter` 或点 **Copy paths**，去掉行列号后按首次出现的顺序去重，
每行一个路径。保留 Windows 盘符和 UNC 路径，跳过已识别的网址、`sandbox:`
链接和 `host:/path` 形式的远端引用。

用 `has:space` 或 `有：空格` 找出含空格的路径，用 `has:absolute` 或 `有：绝对路径` 匹配以 `/` 开头的路径、带根目录的 Windows 盘符路径和 UNC 路径。它们只检查提取到的拼写，不展开 `~`，也不访问文件。条件可组合或用减号排除。例如 `has:absolute has:space ext:rs` 只看绝对路径中带空格的 Rust 文件。

按 `Alt+A` 或选择 **Copy shell arguments**（紧凑布局中为终端图标），将路径复制成 POSIX Shell 参数。复制当前筛选中的本地路径。`Ctrl+Alt+Enter` 仍用于复制主机名。
有效行列号会被去掉，路径按原始拼写和结果顺序去重，每个参数单独引用，空格、单引号、美元符号和通配符都保留为字面内容。
例如 `"src/My File.rs:7" src/lib.rs:4` 会得到 `'src/My File.rs' 'src/lib.rs'`。操作只复制，不会回填或执行命令。
如果路径以 `-` 开头且目标命令支持，请在参数前自行添加 `--`。已有 `Alt+A` 绑定时仍可使用按钮。

按 `Alt+N` 或点 **Copy file names**，只复制筛选结果中的本地文件名。比如
`src/main.rs:8` 和 `tests/main.rs#L42` 只会输出一行 `main.rs`。大小写不同
的文件名分别保留。没有可复制的文件名时，剪贴板保持原样。

要提取 `src` 下的 Rust 文件并跳过生成目录，可输入
`path:src/* -路径：src/generated/* ext:rs`。`path:*` 只保留可用 **Copy paths**
复制的本地路径，匹配时忽略大小写和已识别的行列号。`*` 可跨目录，含空格时可写
`路径：“项目 甲/src/*”`。直接按 `Enter` 仍会复制带行列号的原文。

例如日志里有 `src/lib.rs:12-16`，输入 `行号：14` 可找到它。`Enter` 保留
行号范围，**Copy paths** 只复制 `src/lib.rs`。当前目录的文件请写成
`./lib.rs:12-16`，以便和主机端口范围区分。路径含空格时，给整个引用加引号。

要把不同工具报出的源码位置整理成清单，按 `Alt+L` 或点 **Copy locations**。
`src/App.cs(8,3)` 和 `src/App.cs:8:3` 会合并为一行 `src/App.cs:8:3`，
`README.md#L7-L10` 会转成 `./README.md:7-10`。清单按结果顺序去重，跳过网址、
没有行号的文件，以及可能表示端口的 `app.rs:8`。要明确表示行号，请写 `./app.rs:8`。

只需父目录时，按 `Alt+Enter` 或点 **Copy dirs**。`src/a.rs:7` 和
`src/b.rs:9` 只会输出一行 `src`。没有明确目录的文件名会被跳过。
在窄窗口里，路径、文件名、目录和主机按钮分别简写为 **Paths**、**Names**、
**Dirs** 和 **Hosts**。按 `Ctrl+F1` 或点键盘图标查看快捷键，按 `Page Down`
向下翻页，按 `Esc` 回到原筛选框。
快速提取的筛选条件最多为 2,048 个字符。若提示 **Filter too long**，请检查粘贴内容
末尾的排除条件，缩短后再复制。

要从日志中提取服务地址，可输入 `端口：443、3000-3100 -端口：3001`。只匹配地址和
网址中明确写出的端口，跳过文件行号和未写明端口的网址。
用 `协议：https、ssh` 筛选网址，或用 `scheme:https host:*.example.org port:443`
同时限定协议、主机和端口。`-scheme:http` 排除 HTTP 网址，保留路径和独立地址。
用 `主机：*.example.org 端口：443 -主机：test.example.org` 筛选子域名并排除测试主机。
要匹配根域名本身，用 `host:example.org`。主机筛选只检查已识别为地址或网络
网址的结果，不会把 `example.org:443` 这样的文件名和行号组合当作服务地址。
按 `Ctrl+Alt+Enter` 或点 **Copy hosts**，只复制筛选后的主机名和 IP，转为小写并按
首次出现的顺序去重，每行一个。用户名、密码、端口、路径和查询参数都会省去。
若引号或标点切断了网址的登录信息，快速提取会跳过这个有歧义的网址。

按 `Ctrl+Shift+G` 跨块搜索。在搜索框里用 `F3` 和 `Shift+F3` 循环选择下一条
或上一条结果，用 `Ctrl+Home` 和 `Ctrl+End` 选择首条或末条，按 `Enter` 再跳转。
鼠标悬停不会改选。点结果文字直接跳转，点右侧书签按钮只切换该块的书签。
同一块的其他命中行也会同步更新。`Ctrl+Shift+B` 作用于键盘选中的结果。
已完成的文本卡片用下划线标出当前匹配。Unified 会核对整段命令或输出，
核对成功后直接显示选中的命中行，并高亮这一行的首个匹配。长输出超过核对预算、
内容变化或原文已丢失时，仍可按保留情况跳到命令开头或查看快照。
搜索会检查卡片的原始输出。若筛选隐藏了命中行，或同样的文字可能对应多行，
面板会保留当前结果，便于清除输出筛选后重试。

在 Block 或 Chat 的提示符上按 `Alt+Shift+F` 可筛选选中卡片的输出。未选中时，会打开
最新卡片的筛选框。按 `Esc` 或再次按 `Alt+Shift+F` 可收起筛选框并返回提示符。
下次打开时仍保留原查询。

搜索框有文字时，`Home` 和 `End` 移动输入光标。输入查询并选中结果后，点 **Copy match**
或按默认的 `Ctrl+Shift+C` 可复制完整命中行，包括预览中省略的文字。快捷键优先复制
搜索框中选中的文字。命中行不做脱敏，分享前请检查。搜索尚未完成、命中行可能不完整
或超过 64 KiB 时，剪贴板保持不变。

点 **Context** 或按未改绑的 `Alt+K`，可查看命中行及其前后各两行。它只显示同一条命令或
同一段输出中保留的完整行，用粗体标出命中行。窗口打开后内容固定，`Esc` 返回原搜索。
点 **Copy context** 或按未改绑的 `Alt+C` 可复制显示的原文，含空行，不带行号。
上下文不脱敏，合计最多 64 KiB。邻行过长或含不安全的控制字符时，可单独尝试 **Copy match**。

如果一次构建的报错就占满了 500 行，按 `Alt+I` 开启 **One per block**，
每个块只显示首条命中行。范围为 **All** 时先查命令，再查输出。
按 `Alt+N` 开启 **Newest first**，从最近的块开始查找，块内行序保持不变。
两个开关都在截取前 500 条之前生效，可以叠加。窄窗口下，悬停在结果行或
状态标签上，可查看省略的预览文字或目录信息。当前窗格会记住选择，
按 `Ctrl+Shift+U` 可重置整个搜索。快捷键已改绑时可直接点击相应按钮。

要一次复制结果列表里的命中行，点 **Copy matches** 或按未被改绑的 `Alt+M`。
最多复制 500 条，按显示顺序保留重复行。同一行有多处命中时只复制一次。
整批连同换行最多 64 KiB。任何一条无法完整复制时，原剪贴板都不会改变。

想把报错前后的内容一起发给同事时，点 **Export results** 或按未被改绑的
`Alt+E`。例如，三次执行共命中八行，审阅窗口会列出八行、三个块。每个块按
列表顺序导出一次，包含该块保留的完整上下文。最多取前 500 行对应的块。
即使搜索框为空，也能按目录、退出码或耗时等条件筛选后导出。默认使用脱敏
JSON，也可选择 Markdown 或 **Command summary only**。检查预览后再复制或保存。

要汇总分散的记录，可在结果中点星标或按 `Ctrl+Shift+B`。
打开 JSON 或 Markdown 会话导出，选择 **Bookmarked blocks**，
按执行顺序导出当前窗格的书签。书签范围在打开导出窗口时确定，之后修改书签
需要重新打开窗口。

要看重试后输出变了什么，在 Block 或 Chat 中按 `Ctrl+Up` 选中最近完成的卡片，
点 **Review selected block**，再选 **Compare previous run**。也可以从命令面板
打开 **Compare command output**。Anvil 会向前查找命令原文和工作目录都相同的
最近一次运行。目录未知、命令被截短时不能自动配对。要自己指定两次运行，
用 `Shift+Up` 扩展选区，按 `Enter` 打开审阅，再点 **Compare selected output**。
`Shift+Down` 可缩回选区，`Esc` 清除卡片选择。

在 Block、Chat 或 Unified 中，也可以按 `Ctrl+Shift+G` 搜索或浏览记录。
选中一行，点 **Compare**（`Alt+R`），即可对比同目录下相同命令的上一次运行，
即使它不在结果中。要跨命令或目录对比，先用 **Set baseline**（`Alt+B`）固定一个块，
再改筛选条件，选中另一个块并点 **Compare**。较早的运行始终排在前面。
按 `Esc` 从对比回到搜索，基准仍在。再按 `Alt+B`、重置搜索（`Ctrl+Shift+U`）
或关闭搜索即可清除基准。快捷键已改绑时请使用按钮。

两次运行都有可靠计时时，对比窗口和完整报告会列出各自耗时及差值。
即使两次输出相同，也能看出这次运行快了还是慢了。
当前改动段里，红底 `-` 行是删除的内容，绿底 `+` 行是新增的内容。
用 `F3` 或 `Shift+F3` 在改动段之间循环跳转。
按 `Alt+Home` 跳到第一段，按 `Alt+End` 跳到最后一段。
按 `Alt+W` 或点 **Wrap long lines** 可让长行随窗口宽度换行。再按一次恢复横向滚动。
换行只影响显示，选区和复制内容中的原始换行符都会保留。
输出很长时，按 `Alt+F` 或点 **Fold unchanged lines** 可折叠连续未变行，
保留每段首尾各三行并标出隐藏行数。再按一次展开。切换时保留当前改动。
手动选中的文字如果仍完整可见，选区和选择方向也会保留。
若折叠会隐藏部分选中文字，或展开会替换选中的折叠提示，选区会清除。
复制整份对比时会采用当前显示方式。
按 `Alt+C` 或点 **Copy change** 只复制当前改动段，保留增删标记和换行提示。
按 `Alt+A` 或点 **Copy all changes** 一次复制所有已显示的改动段，段间用空行分隔。
它会省去命令和目录标题以及未变化的行，折叠不会影响结果。对比不完整时附带限制说明。

要单独取出一段日志的新内容，按 `F3` 跳到该段，再按 `Alt+Right` 复制这一段的新增行。
按 `Alt+Left` 复制这一段的删除行。要复制所有改动段的新增行，按 `Alt+=` 或 `Alt++`，
复制所有删除行则按 `Alt+-`。也可以点 **Copy all changes** 旁的箭头，
在 **Current change**（当前段）或 **All changes**（全部改动）下选择复制操作。
窄窗口中按钮会简写成 **Copy edits** 或 **Copy all**。
这些操作只去掉每行开头的一个增删标记，按显示顺序拼接，保留空行和显示的转义字符。
所选范围内没有对应行时，该项不可用，剪贴板内容不变。
输出本身仍可能包含敏感信息，分享前请检查。
要一起复制命令、目录及上下文，可点 **Copy displayed comparison**，窄窗口中显示为
**Copy report**。

### 动态壁纸

点击欢迎卡片底部的主题缩略图，从十二张预览中选择壁纸。悬停或用方向键浏览时，大背景会即时预览，按 Enter 或点击后才会记住选择，按 Esc 取消并恢复原主题。Anvil 会记住选择。工作时可从 **Settings → Terminal & Blocks → Wallpaper** 切换。

默认主题 **Winter** 会飘雪。**Christmas** 有在雪地上走动的驯鹿，**Aura** 的四色光晕每 6.4 秒呼吸一次。还可选择 **Rain** 雨夜玻璃、**Aurora** 北极光、**Sakura** 樱花、**Ocean** 深海、**Meteors** 流星雨、随本机时间变化的 **Daylight**，以及 **Dunes** 日落沙丘、**Fireflies** 森林萤火和 **Orbit** 行星星环。配置文件中的 `welcome_theme` 使用小写主题名，例如 `welcome_theme = "aurora"`。

Block、Chat、Unified 和 Shell 默认沿用淡化的壁纸，保留终端配色。取消勾选 **Keep background** 或设置 `workspace_wallpaper = false` 即可仅在欢迎页显示。Codex CLI 等程序切到备用屏幕时，默认底色仍会透出壁纸。程序指定的背景色、反色文本和选区保留原样。退出备用屏幕后恢复平时的壁纸亮度。移动鼠标时，光晕或粒子会随指针变化。输入、滚动和绘制负载升高时，动画会降低帧率。窗口失焦或系统关闭动画时，壁纸暂停，Daylight 仍每分钟更新。

Shell、Block、Unified 和 Chat 使用同一套终端配色。双击可选取路径和行号、网址、命令参数或中文词段。按住第二次点击向两侧拖动，可以整词扩展或缩回选区。普通文件预览会等待双击判定，避免选词时打开侧栏。Ctrl 点击仍可直接操作。

按 `Ctrl+Shift+P` 打开命令面板，输入 `wallpaper:` 或 `壁纸：` 浏览 12 个场景。每行都有中英文名，**Current** 标出当前选择。输入 `wallpaper:aurora`、`壁纸：极光` 或 `极光` 可直接定位。也可输入部分名称，如 `壁纸：花`。按 Enter 保存场景并显示工作区壁纸，保留已有的动画偏好。按 Esc 取消。指定的场景不存在时，回车不会执行其他命令。

用 `wallpaper:show`（显示壁纸、**Show wallpaper**）和 `wallpaper:hide`（隐藏壁纸、**Hide wallpaper**）控制工作区背景。重复执行同一操作时，显示状态保持不变。可在 `[keybindings]` 中分别设置 `show_workspace_wallpaper` 和 `hide_workspace_wallpaper`。原有的 `wallpaper:toggle`、`wallpaper:motion`、`wallpaper:next` 和 `wallpaper:previous` 仍可用。

场景搜索只在常规和命令模式下生效。`@` 历史、`:` 工作流和 `?` AI 模式保留各自含义。安全模式下不能修改壁纸。

在命令面板（`Ctrl+Shift+P`）中搜索 `壁纸动画`、`切换壁纸动画` 或 **Toggle wallpaper animation**，即可暂停或恢复欢迎页和工作区的动画。也可在设置中取消勾选 **Animate wallpaper**，或设置 `wallpaper_animation = false`。默认开启动画，可在 `[keybindings]` 中为 `toggle_wallpaper_animation` 自定义快捷键。

暂停会保留画面，换主题、隐藏再显示壁纸或重启后仍沿用该偏好。壁纸和宠物动画可分别控制。恢复播放时仍遵循系统减少动态效果的设置。Daylight 在静止时仍按分钟更新，日出和日落时湖面的两处倒影会逐渐交替。

命令面板还提供 **Copy current directory**（复制当前目录）、**Toggle workspace wallpaper**（切换壁纸）、**Next wallpaper**（下一张壁纸）和 **Previous wallpaper**（上一张壁纸）。复制使用打开面板时的原窗格，确认时再次核对当前窗格和隐私状态；远程窗格只复制它报告的目录。目录不可用时会提示原因。壁纸动作在关闭欢迎页后也能使用，上一张、下一张会自动打开工作区背景并保存选择。

这四项动作默认不占快捷键。可在 `[keybindings]` 中配置 `copy_current_directory`、`toggle_workspace_wallpaper`、`next_wallpaper`、`previous_wallpaper`。

## Agent Workspace

在托管的 CLI 会话中按 `Ctrl+]` 可分离当前视图，让进程继续运行。在同一台机器、同一用户
和同一 Workspace 状态目录下，运行 `anvil --jterm-live-sessions --table` 查看会话，
或运行 `anvil --jterm-reattach --pick` 按编号接回已分离的终端。输入编号再按回车，
按 `Esc` 或 `q` 可取消。Anvil、Forge、Ember、Frost 和 Aether 都支持这两个选项。
如果原进程已经重启或被其他视图接回，请重新打开列表选择。

会话较多时，给上面任一命令加上 `--filter "codex 发布"`。
每个词都要出现在提供方、标题或运行编号中，英文忽略大小写，终端输出不参与筛选。
例如 `anvil --jterm-reattach --pick --filter "codex 发布"` 会从 1 开始给匹配的已分离会话编号。
即使只匹配一个会话，也要输入编号并按回车才能接回。

展开左侧 **Agent Workspace**，点带终端图标的 **Codex CLI**，即可只看 Codex CLI 会话。
也可按 `Ctrl+Shift+P`，输入 `codex cli`，选择 **Show Codex CLI conversations**，直接定位到侧栏搜索框。
项目、搜索词、置顶和活动筛选会保留。再点一次 **Codex CLI**，恢复之前的会话类型和提供方。
筛选不会启动或恢复会话。要自定义快捷键，绑定 `open_codex_sessions`。

在可见的本地终端中按 `Ctrl+Shift+P`，搜索 `open codex`、`agy` 或 `antigravity`，选择 **Open Codex CLI in new tab** 或 **Open agy CLI in new tab**。新标签在当前终端的本地工作目录启动对应的交互式 CLI，原标签的输入保持不变。
这两个命令默认不占用快捷键。可在 `[keybindings]` 中使用 `open_codex_cli` 和 `open_agy_cli`，也可使用跨终端别名 `"agent:launch:codex"` 和 `"agent:launch:agy"`。
程序须已安装在桌面环境 `PATH` 的绝对路径中。私密标签、远程会话、安全模式或无法确认本地目录时不会启动。

若想继续最近一次对话，在命令面板搜 `resume codex` 或 `resume agy`。**Resume Codex CLI in new tab** 和 **Resume agy CLI in new tab** 分别在当前本地目录运行 `codex resume --last` 和 `agy --continue`。由 CLI 按自身规则选择会话，可能要求登录或提示没有记录。不会自动发送草稿。可绑定 `agent:resume:codex` 和 `agent:resume:agy`，也可使用 `resume_codex_cli` 和 `resume_agy_cli`。

默认左侧会话导航统一列出本地 Codex / Claude CLI、共享 API 对话和 Agent 任务；单击在中央打开真实会话。支持项目/搜索筛选、置顶、共享草稿、托管 CLI 的 Ctrl+] 断开与跨端重连，API / 原生 Agent 使用 Enter 换行、Ctrl+Enter 发送。API / 原生任务由共享 host 托管，关闭视图不重发请求；会话详情提供精确历史搜索、版本化 Context、审阅后新建 handoff、Changes / Run 证据和显式依赖队列。详见 [Agent Workspace 使用与架构](docs/AGENT_WORKSPACE.md)。 交付组合入口 **Missions** 使用共享 host 保存五仓计划、候选版本与验证证据，并接入已有 Needs-you；详见 [Mission 交付组合与验证边界](docs/AGENT_WORKSPACE_V3.md)。

在会话侧栏打开远端工作区，连接已验证的 SSH 主机后，在 **Project working set** 输入
远端项目的绝对路径。选择 **View terminal screen** 查看当前画面，或在原端释放写入权后
选择 **Continue terminal here** 续接同一个终端。**Detach terminal**、修改项目路径或
关闭该窗口会释放写入权。远端需要运行支持项目续接的 `jterm-sessiond`。

### 在 Codex 中预览本地网页

选中 HTML 文件后，按 `o` 打开预览，按 `e` 编辑源码。预览窗口中按
`Ctrl+F` 或点放大镜查找页面文字。默认忽略大小写，点 **Aa** 区分大小写。
用 `Enter` 或 `F3` 跳到下一处，按住 `Shift` 反向查找。到达末尾后会从头继续。
超过 1,000 处时显示 **1000+ matches**。按 `Esc` 先收起查找栏。

点击标题栏的 **−** 和 **+**，可在 30% 到 300% 之间缩放网页，点击百分比恢复
100%。键盘可用 `Ctrl+-`、`Ctrl++`（或 `Ctrl+=`）和 `Ctrl+0`，也支持数字小键盘。
刷新后保留缩放比例。

开启 **Live** 时，保存文件后预览会保留查找词并重新计数，尽量保持当前阅读位置。
构建工具替换网页或已加载的样式表时，即使文件短暂消失，恢复后也能继续自动刷新。
按 `Enter` 继续定位。`Ctrl+Shift+R` 切换自动刷新，`Ctrl+R` 手动刷新，
`Ctrl+O` 在系统浏览器中打开原文件。

## Highlights

- JWM remote desktop in the command palette (`Ctrl+Shift+P`, **Remote desktop**).
  Install `jwm-remote` on PATH, enter the host address, and connect. The session
  starts in view-only mode. Use the panel to switch authorized sources, inspect
  presentation metrics, release input, or disconnect. Wayland keyboard and
  pointer control uses the host's one-shot lease for a fixed source.

- Native [Vim9 GUI buffer](docs/VIM9_IDE.md): optional IDE panels default off; real Vim 9 editing with
  GTK/Pango buffer rendering from GUI RGB highlights, editor font/line spacing,
  ligatures and native IME preedit; explicit compatibility display for complex
  Vim views. Includes GTK project
  and buffer navigation, project-wide fuzzy quick open, line/column jumps, native
  Vim split controls, protected buffer close, save-all-and-build, project search,
  Problems, asynchronous builds with output, and capability-aware language actions. Start with
  typing `vim` in a local interactive pane; `anvil --ide ~/project` and
  `Ctrl+Alt+I` remain available. Native scrolling preserves trackpad fractions,
  targets individual Vim splits and follows the monitor frame clock.
  Wayland touchpad flicks coast until interrupted. The IME candidate window
  follows the insertion bar inside Chinese preedit text.
- VTE and block-aware terminal modes
- Tabs, backend-inheriting nested split panes, pane zoom, directional focus,
  and session restore
- Drag a single-pane tab to any edge of a target pane to merge it as a split;
  drag a split-pane header back to the tab bar to promote it to a normal tab.
  A short tab hover previews the target page, while center/cancel drops leave
  every existing PTY untouched
- Sidebar tab list and a lazy file tree with byte-exact Linux path identity;
  files are safely shell-quoted before being inserted at the prompt, while a
  non-UTF-8 path is shown unambiguously and never rewritten into another name
- Command palette, command-history picker, parameterized TOML/YAML workflows, and
  fuzzy search. History search includes the complete retained command even when
  its preview is shortened; insertion retains the exact original command
- Search within terminal output with match counts (inexact VTE totals marked
  `+`), previous/next, a regex badge for `/pattern/`, an `Aa` match-case
  toggle, visible regex errors, plus block selection, output filtering,
  bookmarks, copy/rerun controls, and long-command notifications
- SSH host picker, connection status, multiplexing, and reconnect support
- Optional persistent multi-chat AI workspace, inline command generation,
  review-first correction, and a multi-turn Shell Agent with explicit approval
  before execution
- Optional local, no-LLM ASCII organism with durable bounded memory and
  desktop-aware motion modes
- Runnable Markdown notebooks (`.jtnb.md`) with isolated multi-shell cells.
  The viewer is read-only: Python and other non-shell fences are preview-only,
  and Open in Editor hands the file to the desktop default.
- Live appearance settings and a hot-reloaded TOML configuration

## Requirements

anvil targets a graphical Linux desktop running X11 or Wayland. The source
installer prefers [Nix with flakes enabled](https://nixos.org/download/) and
falls back to Cargo when the GTK 4, libadwaita, and native build
dependencies are already available through the system toolchain.

The GTK 4 stack must be recent (glib >= 2.80, pango >= 1.52, gtk4 >= 4.14,
libadwaita >= 1.5). Stable distributions such as Ubuntu 22.04 ship older
versions, so `cargo install --path .` fails in the `*-sys` build scripts. Run
`./scripts/bootstrap_deps.sh` to provision them:

```bash
./scripts/bootstrap_deps.sh            # set up the recommended toolchain (Nix)
./scripts/bootstrap_deps.sh --check    # report what is missing, install nothing
./scripts/bootstrap_deps.sh --backend system --install   # use distro packages
```

It defaults to a Nix-based toolchain (which pins matching library versions
without touching system packages) and can install the distro `-dev` packages
instead with `--backend system`.

Runtime integrations are optional:

- System Python with PyGObject, GTK 3 and WebKitGTK 4.1 for the separate
  Codex HTML preview window. Without these bindings Anvil tries the system
  browser or desktop opener.
- `notify-send` for long-command desktop notifications
- `jq` for `scripts/show-state.sh`
- `cargo-watch` for `make watch`
- `valgrind` or `strace` for the matching debug helpers

## Terminal media

The live GTK terminal displays Kitty graphics, SIXEL and OSC 1337 inline
files up to 4 MiB before base64 encoding. GIFs and short clips advance while
the terminal is idle. Install a color emoji font such as Noto Color Emoji.
For H.264, AV1 and VP9 video install FFmpeg with the `fd` protocol and
`/usr/bin/ffmpeg` and `/usr/bin/ffprobe`, for example FFmpeg 7.1 on Debian 13.
Audio stays muted unless you install `/usr/bin/ffplay` and launch Anvil with
`JTERM_MEDIA_AUDIO=1`. The live owner plays sound once. History and read-only
views stay silent. `JTERM_MEDIA_HWACCEL=auto` is the default. Set it to
`vaapi`, `cuda` or `qsv` to request a device, or `off` for software decoding.
Unsupported acceleration falls back to software.

For long videos, use the sender from a checkout of
[jterm_core](https://github.com/beamiter/jterm_core). In Anvil, from the
jterm_core directory, run `python3 scripts/stream_media.py movie.mp4`.
The sender streams small Matroska chunks over the PTY.

For trusted output, build Anvil from its own repository with
`cargo build --locked --features gstreamer` for native GTK playback.
Set `JTERM_MEDIA_GTK=auto` to try VA and
then stateless V4L2 decoding with direct DMA-BUF import. If no compatible
pipeline opens, Anvil uses FFmpeg. Set `JTERM_MEDIA_GTK=gl` to share final
GL textures after a software decode and GPU upload. See the hardware
requirements and verification commands in
[the GTK playback guide](https://github.com/beamiter/jterm_core/blob/master/crates/jterm_gtk_view/README.md).

On local Linux X11 displays without a visible GPU, Anvil prefers GTK's
Cairo renderer to avoid compiling shaders on the CPU during startup.
An explicit `GSK_RENDERER` setting takes precedence.

## Install

```bash
git clone https://github.com/beamiter/anvil.git
cd anvil
./scripts/install.sh
./scripts/install.sh --backend cargo
./scripts/install.sh --binary /path/to/anvil
./scripts/install.sh --prefix /opt/anvil --data-dir /opt/anvil/share
./scripts/install.sh --dry-run
```

The installer supports `DESTDIR`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and
`CARGO_TARGET_DIR`; it never overwrites an existing configuration. By default
it builds a release binary and installs only user-local files:

- `~/.local/bin/anvil`
- `${XDG_CONFIG_HOME:-$HOME/.config}/anvil/config.toml`
- `${XDG_DATA_HOME:-$HOME/.local/share}/applications/io.github.beamiter.anvil.desktop`
- icons under
  `${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/{scalable,128x128,256x256}/apps/`
  and AppStream metadata under `.../metainfo/`
- shell integration and examples under
  `${XDG_DATA_HOME:-$HOME/.local/share}/anvil/`
- sample workflows under
  `${XDG_DATA_HOME:-$HOME/.local/share}/anvil/workflows/`

`--binary` skips the Rust toolchain for release archives and distro staging.
Its input must be a readable, non-symlink regular file. Bash cannot make the
initial no-follow check and open atomic. Only after the open succeeds and GNU
`stat` verifies that the pathname and Linux `/proc/self/fd` descriptor identify
the same inode is a later pathname replacement unable to change what gets
copied. `mktemp` plus GNU `mv -T` then replaces the destination atomically on
the same filesystem. Errors and exits clean up the private temporary file and
retain the old executable until that rename commits the binary. The rename is
the commit point: a later asset/config failure does not roll the binary back,
and EXIT cleanup only removes a still-uncommitted temporary.
Support tooling, shell integrations, the frozen workflow manifest, notebooks,
AppStream metadata, and icons use the same same-directory temp/rename commit
discipline with explicit public modes. Every source is preflighted before the
build or first write. Initial config creation uses a same-directory temporary
plus a no-clobber hard link; a concurrent creator wins and is retained.
Zero-byte `--binary` inputs and explicit `--backend` plus `--binary` are
rejected. A non-root caller-controlled `DESTDIR` is first normalized by
collapsing repeated separators and lexical `.` components, then every existing
component from `/` through the staging root is checked for symlinks before an
install write or uninstall removal. Recursive purge roots are checked before
ordinary files; normal host prefixes are unchanged. This checks existing state
and does not promise safety against a concurrent path replacement after the
check. Runtime and staging paths must be absolute and may contain spaces or
Unicode, but control characters and lexical `..` components are rejected.
Run `bash scripts/test-install-paths.sh` for the private DESTDIR contract suite.

That desktop integration is what makes anvil appear in the GNOME/KDE
application list with its own icon, ready to pin. Two details matter for it to
show up at all, and the installer handles both:

- `Exec=`/`TryExec=` are rewritten to the binary's absolute path (system
  prefixes such as `/usr` keep the relocatable bare name). A desktop session
  fixes its `PATH` at login, so `TryExec=anvil` fails and hides the entry
  **completely** when `~/.local/bin` is not on that `PATH` — the usual reason an
  install produces no launcher icon. Spaces, backslashes, `$`, quotes and
  backticks are encoded according to the Desktop Entry layers; ambiguous `=`
  and `%` executable paths are rejected with a diagnostic.
- `update-desktop-database` and `gtk-update-icon-cache` are refreshed after
  install and uninstall (a stale icon cache shadows newly installed icons).
  `DESTDIR` builds skip the refresh and leave it to the package manager.

Verify with `desktop-file-validate <entry>` and `gtk-launch
io.github.beamiter.anvil`; use `--no-desktop` to install only the binary.

It never replaces an existing `config.toml`; installed examples live outside
the user-authored workflow directory. Make sure `~/.local/bin` is in `PATH`,
then run:

```bash
anvil
anvil --doctor
anvil --doctor --json            # machine-readable support diagnostics
anvil --check-config             # validate config without exposing its values
anvil --check-config ~/test.toml # validate one file without changing the active path
anvil -c ~/test.toml --doctor    # use one alternate config for this process
anvil --config-path              # print the active config path
anvil --safe-mode                # isolated VTE + sh recovery session
```

Useful headless commands:

```bash
anvil --help
anvil --version
anvil --init-config                 # create config without overwriting one
anvil --check-config --json         # machine-readable schema validation
anvil --config ~/test.toml --config-path # print an explicit effective path
anvil --restore-config-backup       # restore newest valid rotating backup
anvil --shell-integration bash      # print an integration script
anvil --mode vte --no-restore       # launch a fresh compatibility session
anvil -d /path/to/project           # launch in a directory
anvil -e bash -lc 'printf "hello\n"'
```

Source installs made by anvil versions that defaulted to
`~/.cargo/bin/anvil` are not removed automatically. After verifying the new
`~/.local/bin/anvil`, remove that legacy copy manually if it would otherwise
shadow the new binary on `PATH`.

Remove installed binaries and assets while preserving configuration and state:

```bash
./scripts/uninstall.sh
```

Use `./scripts/uninstall.sh --purge-config` only when configuration and runtime
state should also be deleted. Flatpak build, install, and host-command bridge
instructions are in
[`packaging/flatpak/README.md`](packaging/flatpak/README.md).

For development:

Clean checkouts fetch the exact published shared-core revision through Cargo. No
`../jterm_core` sibling or source-materialization step is required. With the GTK 4
and libadwaita development packages installed,
`cargo check --all-targets --locked` and `cargo build --release --locked` work directly.
`scripts/check-clean-build.sh` checks the committed tree in a fresh directory
without a sibling checkout. The historical packaged core archive is not a
production input. Only the independent comparison tests need libvte.
See [Contributing](CONTRIBUTING.md) for the production and test targets.

```bash
make run       # debug build and launch
make test      # historical comparison suite and headless HTML preview checks
cargo test --locked --test terminal_entry jvide_title  # OSC title stack and privacy
make test-display # isolated GTK/VTE regressions under Xvfb
make check     # cargo check --all-targets
make build     # release build
make clippy    # repository lint policy
make security  # dependency audit + ShellCheck
make verify    # full tests, Xvfb regressions, docs, release, script contracts
make help      # all helpers
```

`make package` deliberately uses the host Cargo and system GTK development
libraries. The relocatable archive targets a compatible system-library ABI;
building its bare binary inside Nix would bake `/nix/store` paths into it.

## Diagnostics and recovery

`anvil --doctor` reports configuration, shell, display, integrations, remote
readiness, permissions, and session-state metadata. Add `--json` for automation
or support tooling; neither format includes configuration contents, terminal
history, command output, environment values, or credentials. An ordinary run
may include local paths and the bounded parser reason for the first rejected
workflow file (which can quote part of that file); support-bundle mode redacts
both while retaining the counts. Paths shown by Doctor are bounded and render
terminal controls, newlines, and bidirectional formatting as inert text.

The **command history** check inspects the configured directory, history
file and lock without reading commands, creating files or changing permissions.
A new installation can have no history file yet. An unusable path, an unsafe
link or unexpected permissions produce a warning. On Linux, the recommended
mode for the history file and its lock is `0600`.

When configuration, startup commands, session restore, or an integration causes
a bad launch, use:

```bash
anvil --safe-mode
```

Safe mode starts a local VTE pane with `sh`, skips session restore and persistence,
ignores configured startup commands and remote hosts, disables AI, notifications,
repository probes, history, remote clipboard writes, and jsh update/install
operations, and refuses to save or hot-reload settings for that process.

Create a privacy-preserving support archive with:

```bash
anvil-support-bundle ~/Desktop
```

Review the archive before sharing it. The bundle contains structured diagnostics,
system identity, linked-library information, and file metadata only.

Validate configuration keys, types, ranges, colors, shortcuts, and remote-host
records without starting GTK:

```bash
anvil --check-config
anvil --check-config --json
```

The report names keys and problems but never includes configuration values. If a
bad edit or interrupted recovery leaves the live file unusable, restore the newest
valid rotating backup with:

```bash
anvil --restore-config-backup
```

The command preserves the replaced live file as `config.toml.before-restore`.

## Terminal modes

Cargo builds enable `shared-terminal` by default. Native Linux builds use the
shared runtime for ordinary shells, explicit commands, Block, Chat and Unified
panes. Flatpak host launches use the host bridge with the same runtime owner.
Each pane keeps its PTY, renderer and input method for its lifetime. An unavailable
launch displays its failure in the shared pane.

Legacy renderer comparisons use test builds and builds using
`--no-default-features`. Production shared builds keep the shared owner when
older `JTERM_SHARED_RUNTIME`, `JTERM_SHARED_ACTIVE_TERMINAL` or
`JTERM_SHARED_TRANSCRIPT` environment values are present.

In Settings → **New tab · Ctrl+Shift+T**, choose Shell, Block, Unified or Chat.
The top bar opens a different mode in a new tab in the current directory.
The command palette also offers **New Shell tab**, **New Block tab**,
**New Unified tab** and **New Chat tab**. Each opens a local tab, including when
that mode is already active. These actions preserve the saved default and accept
optional `[keybindings]` keys `new_shell_tab`, `new_block_tab`, `new_unified_tab`
and `new_chat_tab`, with no default shortcuts. Safe mode disables these requests.
It keeps the original shell running and leaves the saved default unchanged.
The configuration key `terminal_mode` and `--mode` both accept `shell`, `block`,
`unified` and `chat`. The older `vte` spelling still selects Shell.

Run `anvil --terminal ~/project` for a fresh Shell window. Interactive
`vim` stays in the terminal with your vimrc and Simple plugins. This window
skips session restore and snapshot saves. Your saved settings and explicit
`anvil --ide` launches stay unchanged. For the equivalent persistent settings,
see [Terminal Vim](docs/VIM9_IDE.md#terminal-vim).

With a matching [JVide](https://github.com/beamiter/JVide), run
`jvide --tui src/main.rs:12` in a local interactive shell. The tab, desktop title,
workspace header and open session menu follow the selected pane's filename and
unsaved marker `[+]` as you edit. The menu keeps its selection when the name
changes. Split headers and menu rows shorten long filenames in the middle.
Leaving Vim restores the shell title. Private tabs keep file details out
of the rename field as well.
Clearing a custom tab name restores the current file title right away.
Anvil advertises `JTERM_JVIDE_TUI=title-v1` to local interactive shells only,
excluding remote launches, scripts and Flatpak host crossings. Set
`let g:jvide_terminal_title = 0` in `~/.vimrc.before` to opt out.

When you start `anvil --terminal` from tmux, screen, Zellij or an
editor terminal, the new local shell drops inherited markers for the outer PTY.
JVide can then follow the new window's title and colors. SSH sessions,
explicit child settings and commands keep their own environment.

JVide shows the current filename and a compact status marker. `[+]` means
this file has unsaved edits. When the current file is clean, `[*]` signals
unsaved edits in another public local file. If neither marker applies,
`JVide [RO] · main.rs` means Vim has set `readonly` or `nomodifiable`.
In `~/.vimrc.before`, use `let g:jvide_terminal_title_readonly = 0` to hide
`[RO]` or `let g:jvide_terminal_title_others = 0` to hide the star.

An imported terminal error adds `E` to the current file's marker. A warning
adds `W` if there are no errors. For example, editing `JVide [E] · main.rs`
changes the title to `JVide [E+] · main.rs`. With edits only in another
file, the marker becomes `[E*]`. Warnings work the same way with `[W+]`
and `[W*]`. Saving leaves the imported result in place. JVide reads the
current quickfix and location lists and keeps `[RO]` when shown. To hide
the diagnostic letter, set `let g:jvide_terminal_title_diagnostics = 0`
in `~/.vimrc.before`.

Narrow tabs in the top bar and sidebar keep the start of the filename and
its extension where possible, for example `[RO] ord….rs`. With less space,
`[E+]` shortens to `E+` and the filename keeps its first characters before
the extension. If only one symbol fits, the tab keeps `+` or `*`.
Widen the tab to restore the full title. Hover over an automatic tab title
to see the complete public title and what the marker means. Search and
screen readers use the complete public title at every width.

On automatic JVide titles, a short line under the marker highlights errors
in red and warnings in amber, even while editing. Unsaved edits without
diagnostics use blue, including `[SH*]`.
The line adapts to the tab's foreground color. Screen readers also get a
description of the marker. Manual and hidden titles keep their usual display.

Anvil checks automatic JVide titles before displaying them. For a dotfile,
a credential such as `id_ed25519` or a key such as `client.pem`, the label
shows only `JVide`. A path, hidden formatting character or filename longer
than 48 Unicode characters in the received title also hides the name and
status marker. This filter leaves other programs' titles and manual names alone.

When a local interactive shell starts, Anvil sets `JTERM_JVIDE_BACKGROUND`
to `light` or `dark` based on the pane's background color. With the default
Spacemacs theme, JVide also checks the actual background via OSC 11 at
startup and when focus returns on Vim builds supporting `v:termosc` and
`TermResponseAll`. With older Vim builds, start a new shell after a theme
change. To keep a fixed background, set `let g:vimrc_background = 'dark'`
or `set background=light` in `~/.vimrc.before`.

From a local source file, press `Space vt` to open another Anvil window at
the project root or run `:JVideTerminal! anvil` for the file's directory.
Use `Space vT` (`:JVideTerminals`) to choose a host. Tab switches between
the two directories, Enter opens a new window and Esc cancels. Press `s` in
the chooser to open a local shell inside Vim at the selected directory.
`F8` hides or restores that shell while keeping unsaved edits in place.

While the embedded shell is visible, the tab shows `JVide [SH]` or
`JVide [SH*]` if a public local file has unsaved edits. Narrow tabs shorten
these to `SH` or `SH*`, then `S` or `S*`. With room for one character, the
star takes priority. Hover over the tab for the full title and explanation.
These titles carry no command, path or alias. Anvil shows only `JVide` if
the marker has extra text. Hide the shell to restore the editor title.
To hide both shell markers, set `let g:jvide_terminal_title_shell = 0`
in `~/.vimrc.before`. Disabling `g:jvide_terminal_title_others` hides the star.

With direct mouse reporting and enough room, click **导入报错** on the
embedded shell to import its output. Click **原终端** below the list to
continue in the same shell. **刷新** reads the output again. You can also
press `s` in the list. From the editor, use `Space vj` to return, `Space vg` to refresh or
`Space vx` to clear imported quickfix results. Use `vJ`, `vG` or `vX` after
`Space` for the current window's location list.

Session restore keeps the mode of each local pane, including split panes.
Changing the new-tab default leaves saved panes in their original modes.
An explicit `anvil --mode shell` overrides the mode for this window, including
restored local panes, without changing the saved preference. Add `--no-restore`
to start fresh. Selecting the current mode on the top bar returns focus to
the existing terminal.

Choose **Duplicate** on a tab to start a fresh local shell in the selected
pane’s mode and available local directory. The foreground command stays in
the original pane. New tabs and panes dragged out to the tab bar appear
after the pinned group. Closing the selected split moves selection to the
next numbered pane, or the previous one when closing the last in view.

**Hide Title Details** masks the tab and split headers and hides the directory
in the bottom bar. When tabs merge, either tab’s privacy setting protects the
whole split. Moving a split back to the tab bar preserves that setting.
Terminal content remains visible.

Chat mode is an independent opt-in presentation with right command capsules,
wide result cards, and a bottom-docked live shell. Select `--mode chat` or
`terminal_mode = "chat"`; see [Chat mode](docs/chat-mode.md). It applies to
new/restored local panes and never replaces a running shell.

Block mode is an optional presentation. Its live shell input is docked in the fixed bottom
composer, independently of history scrolling, and each finished command becomes
a separate block. The same native terminal owns editing, completion, history
and IME; foreground full-screen applications take over the terminal viewport.

The total-history scrollbar adds short theme-red marks at the approximate
positions of failed completed commands. Block cards, marker/navigation actions,
and exact-exit filters all use `jterm_core::block_contract` after anvil has
resolved OSC metadata against its bounded screen capture. Background output —
even a legacy row carrying a nonzero raw status — and commands without a
reported status are therefore not presented as failures.

```toml
terminal_mode = "block"
```

A fresh Block pane with no completed or restored cards shows one accessible,
one-shot orientation card: completed commands become reusable cards; click a
card header to select it, right-click for more actions, and press
`Ctrl+Shift+G` to search. The card retires permanently after the first accepted
human input, completion, or restored history, even if clear, filtering, or
retention later leaves the pane empty. It is a non-targetable, non-measuring overlay, so it
neither consumes live PTY rows nor competes with shell-integration or AI
notices. It temporarily hides while an alternate-screen program owns the
surface and returns afterward, so it never covers the first TUI. Unified and
conventional VTE panes never show it.

With the terminal Find field focused (`Ctrl+Shift+F`), use `F3` or `Enter` for
the next match and `Shift+F3` or `Shift+Enter` for the previous match. The
Find shortcut leaves F3 available to applications when the terminal has focus.
A `+` after the count marks partial results. If a timed scan of completed
commands stops early, move past the last known match or back from the
first to retry it. Hard limits still apply. Closing Find discards
unfinished IME input.

In cross-block search (`Ctrl+Shift+G`), a long result line shows the first
match with nearby text. An ellipsis marks each clipped end. In a narrow
window, hover over a row to read the full preview or over its status
badge to read the outcome, duration and folder when available. Completed text
cards use the same line-by-line regular expression for the result, selection
and highlights. Editing the query clears old results immediately. During a
history refresh you can still move the selection, then jump once the results
are current. Changing a bookmark leaves unfiltered results usable.

Hovering over a result keeps the keyboard selection in place. Click the
result text to jump or the bookmark button on the right to mark its block.
Every matching line from that block shares the same bookmark. `Ctrl+Shift+B`
acts on the selected result even when the pointer is over a different row.

Completed text cards underline the current match. In Unified, Anvil verifies
the entire command or output before showing the selected line and highlighting
its first match. If the text changed, expired or exceeds the verification
budget, Anvil uses the command heading or a retained snapshot when available.
Search scans the original output even when a card has a filter. If the filter
hides the matching row or leaves its identity ambiguous, the palette stays
open on that result so you can clear the filter and try again.

Cross-block search combines `Aa` (case sensitive), `.*` (regular expression),
and `W` (Unicode whole word) controls. `Ctrl+I` / `Ctrl+R` / `Ctrl+W` toggle
them while the query keeps focus; the result scan and the VTE highlight used
after activation share the exact same options. `All / Cmd / Out` restricts the
scan to all text, commands, or output, with `Ctrl+O` cycling the scope before
the 500-hit cap is applied.

If a long build fills the list, turn on **One per block** (`Alt+I`) to
see the first matching line from each run. In **All**, the command is
searched before its output. **Newest first** (`Alt+N`) searches recent
blocks first and keeps the original line order within each block. Both
options apply before the 500-row limit. You can combine them. Use the
buttons if the shortcuts are already assigned.

**Failed**, **Exit**, **Slow**, **Duration**, **Folder**, **Bookmarked** and **Background** apply
before that cap. Type a code or a list such as `1,101,126-127` in **Exit**
and press `Enter` to return to the query. This matches any listed status
and excludes background output and unknown outcomes. Clear the field to
match any status. All selected filters must
match, so clear **Failed** to find successful runs (`0`) or interruptions
(`130`).

Press `Alt+D` to focus **Duration**. Use `2s` for at least two seconds,
`500ms..2s` for an inclusive range, or `..1.5s` for a maximum. Press
`Enter` to return to the query. Bare numbers mean milliseconds. **Slow**
adds a one-second minimum even when a custom range is set. Duration
filters skip background output and runs without reliable timing. Clear
the field and turn off **Slow** to remove both constraints.

Use **Folder** (`Alt+P` if unassigned) to find runs from one project.
Enter `Beam Project` without quotes and press `Enter` to return to the
query. Anvil checks the full working directory recorded for each run,
even when a result shows a shorter path. Matching is literal and case
sensitive, including spaces, regardless of the query toggles. No files
are opened. A folder filter skips background output and runs without a
directory. Clear the field to search all folders again.

An empty text query immediately opens a metadata browser, with optional
filters and one representative row for each eligible retained block that has
meaningful text on the selected surface. Queries above 8 KiB are rejected
before regex compilation, whose heap budget is capped independently. A pane-owned
one-query cache reuses prepared expressions, including invalid regex results,
across continuation slices and refreshes. `All`/`Cmd` browse rows use command
metadata without spending the budget on unneeded output. Result
status includes the current position. With the query focused, `F3` selects
the next result and `Shift+F3` selects the previous one. Both wrap around
and keep the caret in the query. They wait for a complete, current result
list before moving. `Ctrl+Home` and `Ctrl+End` select the first or last result.
Plain `Home` and `End` move the caret in a nonempty query. With an empty
query or focus in the result list, they select the first or last result.
`↑/↓` wraps and `PageUp/PageDown` moves ten rows while keeping the row visible
and the query focused. `Enter` jumps and closes. `Shift+Enter` keeps the palette
open and advances only after a successful live-terminal jump. Snapshot-only
hits still open their snapshot, while unavailable hits stay selected with a
diagnostic instead of fake-stepping.

Reopening restores the query as entered (up to 8 KiB), matching controls,
scope, filters and both result options. These settings stay in memory
for the lifetime of this pane. Anvil clears an oversized query on close.
Invalid **Exit**, **Duration** and **Folder** values stay visible until
corrected or cleared.

`Ctrl+U` clears only the query. **Reset** or `Ctrl+Shift+U` restores the
query, matching controls, scope and all filters to defaults. Changing a
toggle or scope returns focus to the query. You can edit **Exit**, **Duration**
or **Folder** without losing focus as results update.
While open, a 500 ms identity-and-bookmark-revision probe detects completed-block
additions, same-length retention rotation, and bookmark changes, then refreshes
through the existing debounce.
The exact selected hit remains selected when it survives; the probe never clones
command or output text.
Block Search 3.8 keeps the closest surviving old rank when retention removes
that exact hit, avoiding a jump to the first row. Query, matching, scope, or
metadata-filter edits remain new intent and deliberately restart at the top.
Block Search 3.9 adds a pointer-accessible refresh button to the dialog header.
The button and unmodified `F5` share one selection-preserving rebuild
that synchronizes the identity probe so the automatic timer cannot enqueue a
duplicate refresh; modified F5 chords pass through unchanged. The button exposes
its full action name and `F5` shortcut to accessibility clients. Key auto-repeat
is latched, so one physical unmodified F5 press performs at most one rebuild;
pressing F5 with a modifier and then releasing that modifier while F5 remains
held cannot accidentally refresh. Leaving the dialog focus domain clears the
latch, so a window-manager focus change cannot strand F5 after a lost release.
Block Search 4.0 keeps a held opening toggle from immediately closing the new
dialog. The window and search dialog track the same physical key. They ignore
repeats even if you release a modifier first. Releasing the key or switching
away from the window clears that guard. Press the shortcut again to close
search, including after you rebind `cross_block_search`. Refresh and Reset
remain in the title bar while scope, filters and result actions occupy
three compact rows. Each row
automatically scrolls horizontally when the active theme, font, or window width
cannot fit every control, preserving their keyboard order and reachability. A
manual refresh now exposes `Refreshing blocks…` as an accessible status for
one drawable frame before the synchronous bounded rebuild; a generation check
prevents that deferred edge from reviving stale query intent or a closed dialog.
The pending frame callback is explicitly replaced or removed on another search
intent, refresh, or close, so a closed widget without a frame clock cannot keep
the dialog graph alive. The pane keeps a single search dialog until it closes
or its host disappears. Both paths stop pending scans and release the terminal
and result rows.
Block Search 4.1 adds `Background` as a composable metadata condition backed by
the completed record's real commandless-output identity in both Block and
Unified modes. Background records have no command lifecycle, so they never
match Failed, Exit, Slow, Duration or Folder filters even if defensive
legacy input carries contradictory fields; result rows likewise suppress those
raw exit and duration values. Empty-query browsing lists retained commands
without requiring a filter: `All` prefers the first meaningful command line,
and `Cmd` lists command rows without reading their output. `Out` uses the first
meaningful retained output line. Commandless background records in `All` also
require retained output; absent text never becomes a synthetic hit.

With a nonempty search, choose **Copy match** to copy the entire matching
line without its line ending. Rows marked **(preview)** can omit text that the
clipboard will include. Check for sensitive data before sharing these unredacted
lines. The default
`Ctrl+Shift+C` shortcut is available while bound to Copy. It prioritizes
selected query text. `Ctrl+C` keeps the normal text selection behavior.
The search stays open. Pending or stale results, empty lines, lines over
64 KiB, unsafe controls and potentially incomplete lines leave the clipboard
unchanged.

Choose **Copy matches** or press `Alt+M` if unassigned to copy all rows in
the current results, up to 500. Each row contributes one full line, even
when it contains several matches. Identical rows keep their places in the
list. The combined text, including line separators, must fit in 64 KiB.
If any line fails the checks above, the clipboard stays unchanged.

Choose **Context** or press `Alt+K` if unassigned to review the matching
line in bold with up to two complete lines on either side. The view stays
within one command or one output and does not change as new output arrives.
**Copy context** or an unassigned `Alt+C` copies the displayed text including
blank lines, without line numbers or redaction. Press `Esc` to return to
the search. If adjacent lines contain unsafe controls or the excerpt exceeds
64 KiB, try **Copy match** for just the matching line.

Choose **Export results** or press `Alt+E` if unassigned to review the
blocks behind the displayed rows. This also works when browsing with an
empty query. Each block appears once in the displayed order, including
when **Newest first** is active. Even with **One per block**, a full
report retains all available lines from each included block. At the
500-row limit, only blocks represented in those rows are included. Check
for sensitive context outside the matches in the preview or select
**Command summary only**.
See [Export search results](docs/session-export.md#export-search-results).

Bookmarked search is pane-local and runtime-only in both Block and Unified modes.
Use the visible star on any result or `Ctrl+Shift+B` on the selected result;
`Bookmarked` composes with the other metadata filters before scope and the
500-hit cap. Unified bookmarks are removed only when their completed record is
retired, not when bounded output snapshots or visual chrome are discarded.

Unified mode is the default for new local panes and keeps one continuous VTE
scrollback while retaining authenticated
command zones, status chrome, bounded per-zone output snapshots, search/export,
and session replay. Kitty `a=T` images use nonce-scoped row probes and remain
aligned while scrolling and rewrapping; placements outside the live grid are
rejected rather than silently resized:

```toml
terminal_mode = "unified"
```

A compact navigation row keeps **Live** or **Reading history** visible above
the terminal, together with the number of commands completed while you read.
Use **Previous/Next command**, **Find**, **Browse**, **Copy current command**,
and **Return to live** without disturbing the shell's normal key bindings.
The controls fit narrow splits as labelled icons, and the row yields its
space to alternate-screen applications. Return to live scrolls the actual
VTE history to the bottom and restores input focus; native wheel scrolling
and ordinary text selection stay available.

Command jumps use authenticated row locations. If the location is no longer
provable, Anvil offers the existing read-only retained snapshot or a clear
Browse hint. Copy current command uses the explicitly chosen retained record,
preserves multiline commands, and leaves the native text selection untouched.
These palette actions have optional configuration keys but no new
default shortcuts. See [Unified navigation](docs/unified-navigation.md) for
the cursor, copy, and keyboard rules.

**Compare command output** adds a read-only difference view for repeated runs.
In Block or Chat, select one finished card and choose this palette action
or **Compare previous run** in Review. In Unified, choose a command with
Previous/Next or Browse and use the compare icon. Both paths find the nearest
earlier run with the same recorded command text and folder. Automatic pairing
requires a known folder and complete command text. Review remembers the pair
when it opens. If either record disappears, reopen Review to choose again.

In Block, Chat or Unified, open **Search Blocks** (`Ctrl+Shift+G`) and
select a search or browse result. **Compare** (`Alt+R`) finds the previous
run even if it falls outside the results. To compare different commands
or folders, choose **Set baseline** (`Alt+B`), adjust the filters and
choose **Compare** on another block. The earlier run always appears first.
`Esc` returns to search with the baseline intact. Press `Alt+B` again,
reset with `Ctrl+Shift+U` or close search to clear it. Use the buttons
if the shortcuts are already assigned.

To choose both runs yourself, select two cards and choose **Compare selected
output** in Review or use the same palette action. The earlier card appears
first, even if you selected it last. The report includes both IDs, start times,
commands, folders and exit statuses. When both durations are reliable it
also shows the difference in elapsed time, even for identical output.
The bounded worker reports added/removed lines and makes retained-output or
comparison limits explicit. Images and terminal layout are outside text comparison.
The view starts at the first change. In the active group, removed lines
have a red background and a `-` marker. Added lines have a green background
and a `+` marker. Use the header arrows, `F3` or `Shift+F3` to move between
groups. Press `Alt+Home` for the first group or `Alt+End` for the last.
The position counts only changes in the displayed report. Navigation keeps
any text selection intact. Press `Alt+C` or choose **Copy change** to copy
only the active edits, including missing-newline and limit notices. Command
and folder headings stay out of the excerpt. Press `Alt+A` or choose **Copy
all changes** to copy every displayed group in order, separated by blank
lines. Folding does not affect the result. In compact windows the button
reads **Copy edits** or **Copy all**.

To copy just the new output from one part of a build log, press `F3` to
highlight the change, then `Alt+Right`. Use `Alt+Left` for the removed lines
in that change. To collect additions across the report, use `Alt+=` or
`Alt++`. Use `Alt+-` for all removals. The arrow beside **Copy all changes**
groups these actions under **Current change** and **All changes**.
Each action strips one diff marker per line and preserves blank lines and
displayed escapes. A choice is disabled if its scope has no matching lines.
Partial comparisons include a limit notice.

The output can still contain sensitive text. Choose **Copy displayed
comparison** (**Copy report** in a narrow window) for the full displayed
report and its context.

Press `Alt+W` or choose **Wrap long lines** to fit wide output to the window.
Press it again to scroll horizontally. Wrapping preserves your selection and
keeps the original line breaks in copied text.

For long comparisons, press `Alt+F` or choose **Fold unchanged lines**.
Each folded section shows the first and last three unchanged lines and a
count of the hidden lines. The control appears when a section can be folded.
Switching views keeps the active change. If the entire text you selected
stays visible, the selection and its direction stay intact. Selecting
across a hidden section or a fold marker clears the selection on toggle.
**Copy report** includes the fold markers and omits the hidden lines.
Press `Alt+F` again to restore the full view.

Session export starts with the current visual selection when one exists.
The selected IDs are captured when the dialog opens, so later navigation cannot
change the target. Missing or duplicate IDs stop the whole export. Choose
**Failed commands** to include every retained failure in the pane, including
repeated attempts. Choose **Exit codes** to include each command with any
listed status, even after a later retry. **Command duration** accepts the
same runtime bounds as cross-block search. To require both, choose
**Exit codes and duration**. Enter `1,101` with `Alt+E` and `2s` with
`Alt+D` to collect runs that returned 1 or 101 after at least two seconds.
Choose **Working directory** to filter each attempt by its recorded
folder. Add exit codes or a duration range as needed. The report omits
the folder query from its metadata. A full Original report retains the
actual directories.
Choose **Bookmarked blocks** to include the records starred in this pane
when the dialog opened. They appear in session order. The menu also offers
all completed records, explicit IDs and time ranges. Choose **Command summary
only** to keep commands and exit statuses without output, prompts, directory
fields or timing. Command text itself can contain secrets. Review the preview
before saving. Press `Alt+C` or choose **Copy redacted export** to put a
complete redacted report of up to 64 KiB on the clipboard without writing a
file. See [Reviewed session export](docs/session-export.md) for preview and saved formats.

The supported Kitty subset is direct, static `a=T` display (`i`, `c/r/C`,
PNG/RGB/RGBA) plus `a=q`; transmit-only storage, `I`, crop/z/relative placement,
delete and replacement return `ENOTSUP`. Unified honors cell placement. Block
mode retains its established finished-card attachment profile, so it does not
promise in-grid `c/r` placement or replacement semantics.

If a shell omits OSC 133 `D`, a new prompt recovers the record only after the
shell is confirmed as PTY foreground owner. Such a record is explicitly
`boundary_inferred` / degraded and carries no fabricated exit status, end time,
or duration. Replayed and unknown records remain distinguishable in Unified
exports and chrome.

If Unified history is damaged, unreadable, from an unsupported version, or only
partly restored because it exceeds restore limits, a persistent pane notice
explains recovery. Saving, retrying, and closing preserve the existing file;
new history stays in memory until you repair or move the file and reopen the
pane to load it. Keep a backup before changing that file. A missing or fully
restored session remains writable normally.

Use the conventional VTE backend when compatibility with terminal applications
matters more than command blocks:

```toml
terminal_mode = "vte"
```

Block boundaries are most reliable when the shell emits OSC 133 command marks
and OSC 7 working-directory updates. The installer places the integration files
under:

```text
${XDG_DATA_HOME:-$HOME/.local/share}/anvil/shell-integration/
```

Source the file for the current shell. Sourcing unconditionally works in both
anvil backends; the scripts protect against being loaded twice, and terminals
that do not understand the OSC sequences ignore them.

After installing anvil, Bash and Zsh can also load the script embedded in the
binary:

```bash
source <(anvil --shell-integration bash)
```

```bash
# ~/.bashrc
source "${XDG_DATA_HOME:-$HOME/.local/share}/anvil/shell-integration/anvil.bash"
```

```zsh
# ~/.zshrc
source "${XDG_DATA_HOME:-$HOME/.local/share}/anvil/shell-integration/anvil.zsh"
```

```fish
# ~/.config/fish/config.fish
set -l anvil_data_home "$HOME/.local/share"
if set -q XDG_DATA_HOME
    set anvil_data_home "$XDG_DATA_HOME"
end
source "$anvil_data_home/anvil/shell-integration/anvil.fish"
```

PowerShell users can dot-source `anvil.ps1`; its Enter hook requires
PSReadLine. More detail is in
[`scripts/shell-integration/README.md`](scripts/shell-integration/README.md).

CLI completions are embedded for the same four shells. For example, load Bash
completion for the current session with:

```bash
source <(anvil --generate-completion bash)
```

`--completion` is an alias for `--generate-completion`; use `zsh`, `fish`, or
`pwsh` to print those formats for installation in the shell's normal completion
directory.

Shell selection follows this order: `ANVIL_SHELL`, the `shell` config key,
`jsh` when it is executable on `PATH`, `bash -l`, then `sh`.

## Finished Block controls

Hover or select a finished Block to copy its command/output or insert its command
at the prompt for review. Insert does not execute it. **More output actions**
contains Review block details, Filter output, Jump to bottom, and Expand when
the output is long enough.
The menu and focused controls remain available when the pointer leaves the card.

Folder, branch, timestamp and duration wrap below the status/actions in narrow
splits. Hover the timestamp for its full local date and timezone. Folded output
summarizes both text and images; empty text cannot be copied or filtered. Folding
with the pointer preserves terminal focus, and keyboard users can activate the
same controls with Tab and Enter/Space.

### Review before reuse

Selecting cards shows a review shelf with a clear-selection action.
The shelf shows the count when you select more than one card.
Review opens a native responsive dialog, keeping full command text and original
folders readable and selectable alongside outcome, exact duration, lifecycle and
capture provenance. Output and images remain on their original VTE cards; review
does not duplicate, export, or copy them. The history's **Back to live** control
shows newly completed blocks while you read older history.

For multiple selected blocks, Enter and the contextual insert action open this
ordered preview first. **Insert at prompt · does not run** inserts the reviewed
commands into the current shell folder, without changing directories or sending
Enter. The preview is bound to retained block identities: removal or modification
invalidates insertion, and a newly completed block cannot join it. Dirty prompts,
running programs, full-screen apps, shortened commands, unsafe controls, and
lossy multiline paste are refused. A selection above 128 blocks or 2 MiB of
command/folder text is refused as a whole; select fewer cards to review it.
Escape closes review and returns focus to its card control.
A held confirming Enter stays owned until its physical release, so repeats do
not submit the inserted text after focus returns to the terminal. After startup
or a focus change, a mouse-only insertion may consume one extra press/release
cycle for each Enter key whose release has not been observed. A short hint says
“Release Enter, then press it again.” Ordinary terminal Enter is unchanged when
no review action has claimed it; a known release keeps later insertions normal.

## Default shortcuts

Shortcuts are captured at the window level unless noted otherwise. They can be
overridden in `[keybindings]`; the command palette displays the bindings that
are currently active.

| Shortcut | Action |
|---|---|
| `Ctrl+Shift+T` | New tab |
| `Ctrl+Shift+W` | Close the focused pane, or the tab when it has one pane |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste |
| `Ctrl+Shift+Alt+C` | In block mode, copy the selected block's output only |
| `Ctrl+Shift+E` / `Ctrl+Shift+D` | Split left/right / top/bottom |
| `Ctrl+Alt+Arrow` or `Ctrl+Alt+H/J/K/L` | Focus the pane in that direction |
| `Ctrl+Shift+Alt+Arrow` or `Ctrl+Alt+Shift+H/J/K/L` | Resize the active split |
| `Ctrl+Shift+Z` | Toggle pane zoom |
| `Ctrl+Shift+!` | Move the focused pane into a new tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+Alt+P` | Switch to the last used visible tab |
| `Ctrl+PageDown/PageUp` | Next / previous tab |
| `Ctrl+1` ... `Ctrl+8` | First ... eighth tab |
| `Ctrl+9` | Last tab |
| `Ctrl+Shift+P` | Unified command palette (actions, history, workflows, AI) |
| `Ctrl+Shift+Space` | Quick Select to copy a path, URL, address, hash or UUID |
| `Ctrl+Shift+H` | History palette; `Ctrl+R` and `Ctrl+P` remain available to the shell |
| `Ctrl+Shift+F` | Search terminal output with result count and previous/next controls (`/pattern/` enables regex). A trailing `+` means the count is from a bounded snapshot or a different regex engine than VTE. |
| `Ctrl+Shift+G` | In block mode, search command and output lines across all finished blocks |
| `Ctrl+Shift+O` | Settings |
| `Ctrl+Shift+R` | Reload configuration |
| `Ctrl+\` | Toggle sidebar |
| `Ctrl+Alt+B` | Move tabs between sidebar and top bar |
| `Ctrl+Shift+L` | Focus the tab filter |
| `Ctrl+Shift+S` | Remote host picker |
| `Ctrl+Shift+X` | Step to the next failed block, wrapping at the end |
| `Ctrl+Shift+N` | Jump to the oldest block |
| `Ctrl+Shift+A` | Select all finished blocks |
| `Ctrl+Shift+I` | Reinput selected block commands without running them |
| `Ctrl+Shift+K` | Clear all finished blocks in the pane |
| `Ctrl+Shift+Alt+A` | Session AI panel |
| `Ctrl+Shift+Q` | Ask AI about the selected finished block |
| `Ctrl+Shift+M` | Workflows |
| `Ctrl+Alt+G` | AI agent |
| `F12` | Debug dashboard |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Increase / decrease / reset font scale |
| `Ctrl+Alt+-` / `Ctrl+Alt+=` | Decrease / increase window opacity |
| `Ctrl+Up/Down` | Scroll terminal output |

Press `Ctrl+Shift+L` to filter tabs by title or status. Try
`panes:2+ -is:active` to find other tabs with splits, or `title:is:split`
to search for those words in the displayed title. When a nonempty query leaves
one visible tab, press `Enter` to focus that tab's active terminal. With
zero or several matches, the filter keeps focus. The query stays in place
until you edit or clear it. In a compact window, press `Esc` in the filter
to close the drawer and return to the terminal.

In the **Files** sidebar, choose **Filter files** and enter part of a name.
To search the displayed path relative to the current root, use
`path:src/main.rs` or `路径：资料 夹/说明`. Matching ignores case and keeps
parent directories visible. The filter uses loaded rows only and respects
the hidden-file setting. Expand a directory first to load its children.

In a [local source preview](docs/local-source-preview.md), click a line and
press `Alt+C` or choose **Copy location** to copy its absolute path and line
number, for example `/work/app/src/main.rs:42`. A **Find** match or a jump to
an explicit column includes that column, as in `/work/app/src/main.rs:42:7`.
An external tool’s reported column is omitted until you select a source position.
Press `Ctrl+G` and enter `42:7` or `42：7` to highlight the seventh Unicode
scalar on line 42. Tabs and wide characters each count once. Tools that
count bytes or display cells can report a different column.

Select several lines or enter `12-16` with `Ctrl+G`. Press `Alt+C` or choose
**Copy range** to copy a reference like `/work/src/app.rs:12-16`. Press
`Alt+L` or choose **Copy lines** for the full lines of source text, including
indentation and internal line breaks. Use `Ctrl+C` for just the selection.
Opening that reference from terminal output requires confirmation. Anvil tries
the complete filename first, then the range if the literal file is missing.

Select up to 256 characters on one source line and press `Ctrl+F` to find
that text. If the selection is an indexed match, `F3` moves on from that
occurrence even when the line contains several matches. In the Find field,
use `Alt+A` for case sensitivity and `Alt+W` for whole words. `Ctrl+Home`
and `Ctrl+End` jump to the first and last indexed matches.

In an image preview, drag to pan and use `+`, `-` or `Ctrl`+scroll to zoom
around the center of the visible region. Press `0` to fit the image.

Press `Ctrl+Alt+P` twice to switch to the previous tab and back. Each tab
keeps its selected split. Reordering tabs, changing splits and previewing a
drop target leave the pair intact. Tab shortcuts follow the filtered tab list
and skip closed tabs. With no other visited tab visible, Anvil shows a hint
and leaves the current tab and shell input unchanged.

Choose **Switch to last used tab** in the command palette or set
`switch_to_last_used_tab` under `[keybindings]` to a new chord or `false`.
An existing custom binding for `Ctrl+Alt+P` takes precedence over the default.

Open the command palette with `Ctrl+Shift+P` and type `查找文本` (Find),
`跨块搜索` (cross-block search), `命令历史` (command history) or `快速提取`
(Quick Select). Press `Enter` to run the highlighted command. Use `左右分屏`
for side-by-side panes and `上下分屏` for stacked panes. Complete phrases
also match with spaces, including full-width spaces as in `左右　分屏`.
While composing text, the input method handles the arrow keys, `Enter`
and `Esc`. Confirm the candidate before selecting a command.

Use `@git` for fuzzy history search. To find a case-sensitive sequence
in the command itself, type `@=git status`. This also finds
`git status --short`. Results appear newest first. Spaces after the
prefix are skipped, while spaces within or at the end of the search
text count. Directory names and exit codes are excluded from this search.
Commands up to 4 KiB appear in full. For a match far down a longer line,
the result shows the start of the command and the matching passage,
with an ellipsis marking omitted text.
Press `Enter` on a history result to insert the full command for editing.
Press `Enter` again in the terminal to run it.
To copy the selected history command without inserting it or closing the
palette, press `Ctrl+Shift+C`. This places the entire command, including
any secrets or text omitted from the row, on the system clipboard. If you
reassign or disable the default copy shortcut, use **Copy command**.
Queries above 65,530 UTF-8 bytes clear the results. Shorten the query and
check the end of any pasted text before picking a command.

Type `@!` to list commands whose latest saved run failed, newest first.
Use `@!cargo` for fuzzy matching within those results. To find an exact,
case-sensitive sequence in the command itself, use `@!=cargo test`. This
also finds `cargo test --release`. Each command appears once. A later
saved success, interruption or suspension clears that failure.
Live commands without a saved outcome cannot establish a failure.

Use `@cwd:project cargo` to filter by the last saved working directory
of each command. Anvil looks for a case-sensitive substring of the full
directory, even if the displayed label is shorter. No path is expanded
or read. Commands without a saved directory are skipped. With no command
text, results appear in saved order, newest first.

Quote a directory containing spaces, as in `@cwd:"my project" =cargo test`
or `@目录：“my project” =cargo test`. The text after the filters searches
only the command, fuzzily by default or literally with `=`. History also
accepts `cwd:project` without the `@`. To find a literal `cwd:` in the
command, use `@=cwd:`.

Combine the two filters in either order, for example
`@cwd:"my project" exit:1,101 =cargo test`. Put each filter before the
command text and use it once. Both must match the same latest saved run.
If a command failed in one folder and later succeeded in another, only
the second folder and status are searchable for that command. Use
`@cwd:project =exit:101` to find the literal text `exit:101` in a command.

Use `@exit:101 cargo` for a fuzzy search among commands whose latest saved
run reported 101. Use `@exit:101 =cargo test` for case-sensitive text in the
command itself. Separate the code from the search text with a space. History
(`Ctrl+Shift+H`) also accepts `exit:0` without the `@`. The Chinese form
`@退出码：101` works in both places. To search for the literal text `exit:101`,
type `@=exit:101`.

Try `@exit:1,101,126-127 =cargo` to include any of those four codes. Codes
use one to three ASCII digits from `0` to `255`. Ranges include both ends.
Separate items with `,`, `，` or `、` without spaces. The list can contain up
to 64 characters. Incomplete lists and reversed ranges show an error.

If a build exits with 101 and the retry succeeds, its saved status is now
`0`. Use **Exit** in cross-block search or **Exit codes** in session export
to find the earlier attempt in the current pane. Both accept the same list
without the `@exit:` prefix.

Quick Select 中按 `Alt+D` 复制当前筛选中的文件父目录，同一目录只出现一次。也支持原有的 `Alt+Enter`。`Page Up` / `Page Down` 按窗口中实际分配的行高度翻页，`Ctrl+Home` / `Ctrl+End` 跳到首尾，`Ctrl+P` / `Ctrl+N` 移动上一项或下一项。输入法候选期间这些操作不会复制内容。

Press `Ctrl+Shift+Space` to open **Quick Select**. You can also press
`Ctrl+Shift+P`, search for `Quick Select` and press `Enter`. The picker freezes
matches from this pane when it opens. Filter by text or type, e.g. `path`,
`url`, `address`, `hash` or `uuid`. Use ↑/↓ or Page Up/Down, then `Enter`
to copy. `Alt+1` through `Alt+9` copy the corresponding filtered item.
`Ctrl+Enter` copies all matches once each, one per line. `Esc` cancels.
Press `Ctrl+F1` or click the keyboard icon to see all shortcuts. Use
`Page Down` to scroll and `Esc` to return to the filter.
Filters can contain up to 2,048 characters. If **Filter too long** appears,
check for missing exclusions at the end of the paste and shorten the filter
before copying.

窄窗口会在列表中直接折行显示完整路径。选中的结果超过一屏时，可用 `Page Up` 和 `Page Down` 在这条结果内翻页，用方向键切换结果。

Long results wrap inside Quick Select. When a selected result fills more
than one screen, `Page Up` and `Page Down` scroll through it before
moving on. Use ↑ or ↓ to switch results immediately. Copying preserves
the original value without the visual line breaks.

在 Quick Select 中输入 `序号：1、3-5`，一次选出当前结果的第 1、3、4、5 条。用 `-序号：2` 跳过第 2 条。序号从 1 开始，按普通筛选、重复判断和去重之后的顺序计算。多个序号条件使用同一份编号，结果保持原顺序。要筛选文件中的源代码行号，请用 `行号：`。

Use `rows:1,3-5` to pick results 1, 3, 4 and 5 for copying. Add
`-rows:4` to skip the fourth result. All row conditions refer to the same
list after ordinary filters, `repeated:` and `unique:`, regardless of term
order. Ranges are inclusive. Overlapping ranges keep one copy in list
order. Use `line:` for source line numbers.

For example, `ext:rs unique:path rows:2-4` picks the second through fourth
distinct Rust files. The remaining rows are renumbered for navigation.
`Alt+1` copies the first visible result, `Ctrl+Enter` copies the selected
subset, and `Shift+Enter` copies that subset as JSON. After position 9
the label shows a number such as `#10` without an Alt shortcut.

Quick Select 支持用减号排除引号内的整段文字。例如 `ext:pdf -“内部 草稿”` 会排除文件名或路径中包含“内部 草稿”的结果，保留其他 PDF。普通的 `-draft` 仍按字面搜索。引号缺失或排除词含不可见控制字符时，修正筛选条件后才能复制。

用 `有：位置`（`has:location`）只看 **Copy locations** 能复制的本地源码位置。`有：行号 -有：位置` 可找出带行号、但不能转换为本地位置的条目，例如网页上的行号锚点。用 `有：主机 -有：端口` 挑出未写明有效端口的主机。

同一个文件报了多次错时，用 `去重：路径 后缀：rs` 为每个 Rust 文件保留第一条匹配记录，包括原始行列号。要区分同一文件的不同报错位置，改用 `去重：位置`。还可以按 `主机`、`父目录` 或 `文件名` 去重。用 `有：路径` 或 `有：文件名` 保留所有可复制对应字段的记录。

用 `重复：路径 后缀：rs` 查看同一个 Rust 文件下的多条匹配记录，包含第一条。加上 `去重：路径` 即可只列出有多条记录的文件，每个文件保留一条。用 `有：主机 -重复：主机` 查找只出现一次的主机。重复次数按筛选后不同的原始记录计算，同一条原文在屏幕和历史中出现多次仍只算一次。

Use `unique:path ext:rs` to keep the first matching result per Rust file.
For example, if `src/lib.rs:5` and `src/lib.rs:9` both match, **Copy all**
keeps `src/lib.rs:5` with its line number. Add `line:9` and the second
result wins, regardless of filter order.

Choose one key from `path`, `name`, `parent`, `location` or `host`. Each key
uses the corresponding copy action's spelling and skips rows that lack that
field. For example, `unique:host -has:port` keeps one original result for
each host without an explicit port. To keep all rows with a copyable path
or filename, use `has:path` or `has:name`. Negating `unique:` or combining
different keys disables copying until corrected.

Use `repeated:path` to show **all** matching rows whose path occurs at
least twice. For example, given `src/lib.rs:5`, `src/main.rs:3` and
`src/lib.rs:9`, it keeps both locations in `src/lib.rs`. Adding `line:9`
leaves no repeated path. Adding `unique:path` instead keeps just
`src/lib.rs:5`. Identical original values already count as one row.

Choose one field for `repeated:` from the same five fields as `unique:`.
Quick Select applies ordinary filters first, counts repetitions next,
and picks unique rows before applying `rows:`. You can combine
different fields, e.g. `repeated:name unique:path`. An exclusion such as
`-repeated:host` keeps singletons and rows without a host. Add `has:host`
to require a host. Conflicting repetition filters disable copying.

Use space-separated keywords in any order. For example, `type:path src .rs`
matches only paths containing both `src` and `.rs`. Line anchors such as
`lib.rs#L7-L9` and visible `sandbox:/mnt/data/…` paths are copied as displayed.
Use `type:path,url src` or `类型：路径，网址 src` to find paths and URLs containing
`src`. Prefix a type list with `-` to exclude it, e.g. `-type:address,hash`.
Chinese labels are `路径`, `网址` (or `链接`), `地址`, `哈希` and `标识符` (UUID).
Use `,`, `，` or `、` without spaces inside a list. Separate terms must all
match. An empty or unknown type displays `Invalid type` and disables copying.

Use `scheme:https,ssh` or `协议：https、ssh` to match URLs by their outer
scheme. Combine it with host and port filters, for example
`scheme:https host:*.example.org port:443`. An exclusion such as
`-scheme:http` keeps paths and bare addresses. Supported schemes are
`http`, `https`, `ws`, `wss`, `ssh`, `git`, `git+ssh`, `ftp`, `sftp` and
`file`. Scheme names ignore case. An invalid list disables copying.

Use `has:host` to show only entries that contribute to **Copy hosts**.
Combine it with `has:port` for an explicit port from 1 to 65535 or
`-has:port` to omit those entries. Quick Select does not infer ports from
URL schemes. A source line such as `src/app.rs:443` is a location, so
`has:location` matches it and `has:port` skips it.

Use `port:443,3000-3100 -port:3001` or `端口：443、3000-3100 -端口：3001`
to filter addresses and URLs by explicit port. This matches `[::1]:3000`
and `https://example.org:443` but skips `src/app.rs:443` and URLs without an
explicit port. Use numbers from 1 through 65535.

Use `host:example.org` for an exact host or `主机：*.example.org` to match
subdomains at any depth. The wildcard excludes the bare domain. Combine
`host:*.example.org port:443 -host:test.example.org` to skip a test host.
Matching uses the host in a network URL or address, ignoring case. It
performs no DNS lookups. For IPv6, try `host:[::1]`. A bare
`example.org:443` can also be a filename and line number, so only a
recognized network item such as `https://example.org:443` matches this filter.

Press `Ctrl+Alt+Enter` or choose **Copy hosts** to copy one hostname or IP
address per line from the filtered results. This strips URL credentials,
ports, paths, queries, fragments and IPv6 brackets. Hosts are lowercased
and deduplicated in first-seen order. Equivalent IPv6 spellings are kept
distinct. For example, `https://user@API.example.org:443/status` and
`ssh://api.example.org:22` produce a single line, `api.example.org`. Quick
Select skips ambiguous URLs when punctuation splits the login credentials.

Use `source:grid` or `来源：屏幕` for the displayed grid and `source:history`
or `来源：历史` for items from completed command output. If a value occurs
in both, the grid copy wins. For example, `source:history ext:rs line:8`
finds Rust locations covering line 8 in older output. Use `-source:history`
to exclude older output. An empty or unknown source disables copying.

A displayed path such as `“./monthly report.pdf”` stays in one piece. Use
`type:path "monthly report"` to match that sequence, including the space.
Quoted phrases search only the value you would copy, ignoring case.
Use `type:path -"test data"` to exclude paths containing that exact phrase.
Keep the minus sign next to the opening quote. Unquoted `-draft` still
matches a literal hyphen followed by `draft`. Use
double quotes, `“”`, `「」` or `『』` and separate terms with spaces. Empty or
unfinished phrases display `Invalid phrase` and disable copying.

Quick Select 内按 `Ctrl+F` 可回到筛选框并选中当前查询。命令面板和 Quick Select 会根据当前列表的可见高度和实际换行位置处理 `Page Up`、`Page Down`。窗口或字号变化后，下一次布局会重新计算翻页距离。

在 Quick Select 中用 `has:line` 查找带有效行号的位置，`has:column` 进一步要求列号，`has:parent` 只保留有明确父目录的文件路径。可用 `tree:src has:line -has:column` 提取源码树中只有行号的记录，也可写成 `目录树：src 有：行号 -有：列号`。网址的端口不算行号，查询词本身可用双引号包住进行字面匹配。

Quick Select 支持按完整目录筛选。用 `parent:src` 只看直接位于 `src` 的文件，用 `tree:src -tree:src/build ext:rs` 检索整棵子树并排除构建目录。也可输入 `目录树：“项目 甲” -父目录：“项目 甲”` 只看下级目录。匹配忽略大小写，保留 `src`、`./src`、`/src` 的区别，不访问磁盘，不改写复制内容。

Use `ext:rs,md` or `后缀：rs、md` to filter paths and URLs by filename.
For example, `type:path ext:rs -ext:test.rs` excludes files ending in
`.test.rs`. An initial dot is optional. Compound extensions such as `tar.gz`
work, and `.env` alone has no extension. The filter skips source locations
and URL queries and fragments. Copying keeps the original text intact.
You can also use `扩展名` for `ext`. Empty list entries and wildcards such
as `*.rs` disable copying until corrected.

For compiler output such as `Program.cs(8,3): error`, filter by
`name:program.cs` or `ext:cs` to copy `Program.cs(8,3)` with its coordinates.
A bare filename needs a colon after the position to distinguish it from
an ordinary function call. Drive paths such as `C:/src/Main.cpp(42)` and
UNC paths such as `\\server\share\Main.cpp` also work. At the start of a
diagnostic line, `C:\My Project\Main.cpp(42): error` can contain spaces.
Elsewhere, quote the entire path when it contains spaces.

Quick Select keeps spaces in stack traces. For `File "/work/my app/main.py", line 14`,
use `ext:py line:14` to copy `/work/my app/main.py:14`. For
`at parse (/work/a b.ts:14:2)`, use `line:14 col:2` to copy `/work/a b.ts:14:2`.
It also recognizes Rust source arrows, Java frames, .NET source lines,
Go trace locations and quoted compiler paths. A keycap such as `*️⃣`
in a filename is literal. Only a plain `*` acts as a wildcard.

For a search result such as `src/lib.rs:8:2:let value = 1;`, Quick Select
offers `src/lib.rs:8:2` and scans the rest of the line separately. This
also works with `rg -n` output without a column. The location must start
the line with an unquoted path containing a directory and an extension.
For `net/config.ini:16:192.0.2.7:8080`, use `line:16` to select the file
location or `type:address` to select the address with its port.

Use `has:location` for entries that **Copy locations** can turn into
local source references. This preserves individual results and their
original spelling. The copy action normalizes and deduplicates them.
Use `has:line -has:location` to find other references with line numbers,
such as URL anchors.

Use `line:8` or `行号：8` to find `src/lib.rs:8:2`, `Program.cs(8,3)` and
file links whose anchor spans line 8, such as `README.md#L7-L12`.
A range such as `src/lib.rs:7-12` also matches `line:8`. Include a directory
or use `./lib.rs:7-12` to distinguish it from a host with a port range.
`Enter` keeps the full reference. **Copy paths** removes the range.
Try `ext:rs line:7,12-20 -line:15` to select Rust locations on line 7
or lines 12 through 20 and exclude any span that covers line 15.
The line filter ignores columns, ports and URL query values.

Use `col:3` or `列号：2-8` to match explicit column numbers in file
locations. For example, `dir:src line:8 col:2,4-9 -col:5` includes
`src/lib.rs:8:2` and `src/Program.cs(8,4)` but skips `src/lib.rs:8`.
File links with only a line anchor have no column. Both filters require
positive numbers. Incomplete or reversed ranges disable copying.

Press `Shift+Enter` or choose **Copy JSON** (**JSON** in a narrow window)
to copy all filtered values
as a JSON array of strings in display order. Even a single match keeps
its brackets, for example `["./src/main.rs:7:2"]`. Empty results and
invalid filters leave the clipboard unchanged.

Press `Ctrl+Shift+Enter` or choose **Copy paths** to copy one file path
per line from the filtered results. Anvil removes recognized line and
column numbers and `#L` anchors, then keeps the first occurrence of each
distinct spelling. For example, `src/lib.rs:8:2` and `src/lib.rs:10`
produce one line, `src/lib.rs`. Paths keep their original case and spaces.
Windows drive letters and UNC paths are preserved. Quick Select skips
recognized URLs, `sandbox:` links and `host:/path` references. It does
not look up files or hosts. With no eligible paths the clipboard stays
unchanged.

Press `Alt+N` or choose **Copy file names** (**Names** in a narrow window)
to copy just the file names in display order. For example, `src/main.rs:8`
and `tests/main.rs#L42` yield one line, `main.rs`. Different spellings,
including differences in case, stay separate. With no eligible names the
clipboard stays unchanged.

Press `Alt+L` or choose **Copy locations** to collect distinct positions in
display order. For example, `src/App.cs(8,3)` and `src/App.cs:8:3` yield
one line, `src/App.cs:8:3`. The action quotes an entire reference containing
spaces and turns local anchors such as `README.md#L7-L10` into
`./README.md:7-10`. It skips URLs, missing or ambiguous coordinates and
bare names followed by one colon and a number, which can be hostnames with
ports. Write `./app.rs:8` to make a local line number explicit.

Press `Alt+Enter` or choose **Copy dirs** (**Dirs** in a narrow window)
to collect the distinct parent directories in the same order. For example,
`src/a.rs:7`, `src/b.rs:9` and `tests/c.rs` produce two lines, `src` and
`tests`. Anvil skips bare filenames and preserves explicit parents such as
`.`, `..`, drive roots and UNC share roots without resolving them on disk.

Use `path:src/* -path:src/generated/* ext:rs` to match Rust files below
`src` outside its generated directory. `path:*` matches every local path
eligible for **Copy paths**. Matching covers the entire path, ignoring
case and recognized coordinates. An asterisk can span directories. Keep
the original slash or backslash spelling and quote spaces, for example
`路径：“项目 甲/src/*”`. An exclusion alone keeps non-file results. Empty
patterns, unmatched quotes or `?` disable copying. Pressing `Enter` still
copies the original text with coordinates.

Use `name:main.rs` or `文件名：main.rs` to match the complete filename,
ignoring case. For example, this finds `src/Main.RS:7:2` and keeps the
line and column when you copy it. An asterisk matches zero or more
characters. Try `ext:rs -name:*.test.*` to exclude test files, or
`name:"annual report*.pdf"` for names with spaces. An empty pattern,
unpaired quotes, directory separators or `?` disable copying. To search
for the literal text `name:main.rs`, type `"name:main.rs"`.

Use `dir:src` or `目录：src` to match a complete directory name at any
depth, ignoring case. Try `dir:src ext:rs -dir:generated` to select Rust
files under `src` and skip generated code. `dir:test*` matches `test` and
`tests` within a single path component. Use `目录：“My Files”` for spaces.
The filter skips filenames, URL hosts, queries and fragments, Windows
drive letters and UNC hosts, and the components `.` and `..`. The same
pattern rules as `name:` apply. Copying preserves the original location.

Adjacent Markdown links appear as separate entries. For example, when the
terminal displays `[source](./src/file name.rs#L1-L2)`, type `type:path file`,
select the entry and press `Enter` to copy `./src/file name.rs#L1-L2`.
The filter stays local, including queries beginning with `?`. Copying
never runs a command, opens a link or types into the shell.

The snapshot starts with the terminal grid and can include output from
up to 32 recent completed commands. Alternate-screen programs only
contribute their own grid. The picker scans up to 128 KiB and shows at most
128 distinct values, skipping tokens over 2,048 bytes.
The list stays fixed as new text arrives. Press `F5` to refresh this pane,
keep the filter and select the first match. Refresh clears old results.
If the pane is temporarily unavailable, press `F5` to retry.
Finish or cancel any input-method composition before copying or refreshing.
After filtering, use the arrow keys to bring the selected path into view.
A **Limited snapshot** can also mean a line was clipped or had hidden
text. Links are matched by visible text. The picker never copies an
invisible OSC 8 destination in place of its label.
Rebind `quick_select` in the `[keybindings]` section of `config.toml`.

Block mode also has context-sensitive navigation:

- `Ctrl+Home` / `Ctrl+End` and `PageUp` / `PageDown` navigate completed output
  while no command or full-screen application owns the viewport. Bare `Home` /
  `End` belong to the shell, so they still move the cursor within the command
  being typed.
- With one or more blocks selected, `Up` / `Down` moves the active edge,
  `Shift+Up/Down` extends the range, `Home` / `End` moves the selection to the
  oldest / newest block, `Delete` removes the selection (with Undo), `Enter` recalls
  a single command or opens an ordered review for multiple cards, and `Escape`
  clears the selection. While a command
  runs, `Delete` still belongs to that program. These keys keep
  working after a finished command/output surface or card header takes focus;
  ordinary typing still returns safely to the live prompt through its IME.
- The selection hint reports how many cards are selected and distinguishes
  `Enter recall` from `Enter review all`; it no longer makes a static
  prompt-readiness claim. A refused plain Enter is consumed, rings, and briefly
  shows the busy, dirty, unsupported-paste, or unsafe-command reason instead of
  reaching a dirty prompt or running program. Multiline/multi-card recall also
  requires bracketed-paste
  support; without it the whole action is refused rather than silently keeping
  only the first command.
- A visible text highlight always wins over whole-card copy, even if a card
  selection still exists. `Ctrl+Shift+C` aggregates selected command/output/live
  VTE text in document order; an oversized aggregation fails atomically instead
  of falling back to unrelated card content.
  Within one terminal, dragging keeps VTE's native cell/word/line selection.
  A drag across terminal surfaces selects whole surfaces, marked by accent
  outlines; copying reads their retained rendered text in document order.
  Cross-selection does not claim PRIMARY or change the clipboard until Copy.
  If a selected surface disappears or changes, the range is cleared; an
  incomplete, oversized, or slow capture never copies only a partial range.
- All history insertion surfaces require lossless encoding. A multiline card is
  therefore left untouched when bracketed paste is unavailable instead of being
  reported as inserted after only its first line was written.
- `Ctrl+Enter` directly re-runs only one selected foreground card whose command
  is complete and single-line, and only at a verified empty, foreground-owned
  prompt with no pending Agent/review submission. A refused re-run consumes the
  chord, rings, and briefly shows the refusal reason instead of allowing VTE to
  submit unrelated prompt contents. An
  admitted re-run first inserts without Enter, waits for the exact stable VTE
  rendering, and sends CR only in the second phase. The
  active card's hint omits the action whenever the selection itself is not
  eligible.
- `Delete` removes the selected finished cards (or the right-clicked set from
  `Delete Block` / `Delete N Blocks`). Removal persists immediately, clears
  find, and raises the same pane-bound Undo toast Clear Blocks uses, so a
  crash cannot resurrect the cards and the gaps reopen in place. While a
  command is running, Delete still belongs to that program.

Every history-recall entry point, including card actions and contextual insert,
uses the same verified empty-prompt guard, so it cannot erase or splice into an
existing edit. Alternate-screen ownership suppresses Block selection navigation
entirely, preventing a hidden selection from appearing after a TUI exits. Card
action strips that fade out are also insensitive and non-targetable, so Tab or
stale keyboard focus cannot activate an invisible action on an old card.
- A focused card-header button keeps ordinary GTK Return/Space activation;
  only the explicit Ctrl+Enter chord is delegated to Block re-run.
- `Ctrl+Shift+B` bookmarks the selected block, or the newest block when nothing
  is selected.
- `Ctrl+,` / `Ctrl+.` jumps to the previous / next bookmarked block. Until a
  block is bookmarked both chords reach the program in the terminal.
- `Alt+Shift+F` toggles the selected or most recent block's output filter.
  Opening it unfolds the output. Press `Esc` or repeat the shortcut to return
  to the prompt. Reopening the filter restores the previous query.
- `Alt+Shift+O` folds or unfolds that block's output.

Jump-to-oldest failed/slow/pinned, previous-failed, and pinned-navigation
actions remain available in the command palette and can be assigned in
`[keybindings]`, but have no default shortcuts.

**Collapse selected output** and **Expand selected output** apply to the complete
explicit finished-card selection. They have no default shortcut; bind
`collapse_selected_blocks` / `expand_selected_blocks` in `[keybindings]` if desired.
A stale selection refuses the entire batch, empty selection does not target the
newest card, and cards without collapsible output stay unchanged. The completion
notice counts only changed cards. These actions preserve selection, focus, and
live input while updating the virtualization heights once. See
[Block workspace navigation and triage](docs/block-workspace.md) for browse
semantics, shared pane navigation, and focused regression commands.

## Installing and updating jsh

anvil prefers its companion shell [`jsh`](https://github.com/beamiter/jsh) and
falls back to bash only when it cannot find one. The palette action
**Install or update jsh** runs the installer in a dedicated VTE tab: the tab is
the progress UI, so it can be interrupted with Ctrl+C and it waits for Enter
before closing, instead of a failure flashing past.

The installer is embedded in the binary, so a machine that has never had jsh can
still bootstrap one. It verifies the download's checksum, swaps the binary in
with `rename(2)` — **shells that are already running keep the version they
started with; new tabs pick up the new one** — keeps the previous binary for
rollback, and reports when `PATH` resolves `jsh` to some other binary of the
same name rather than this shell.

When jsh is missing or a newer one is published, a toast offers the same action.
The check runs on a worker thread, never installs anything by itself, and stays
silent when it cannot reach the network:

```toml
jsh_update_check = "daily"    # "startup" every launch, "daily" cached, "never" off
```

`daily` reuses the installer's own cache (`~/.cache/jsh/update-check.json`), so
several jterms open at once still cost one request a day.

## Configuration

When the default `JetBrainsMono Nerd Font Mono` is unavailable, rendering uses
the system `Monospace` family. Saved settings and custom font families/lists are
unchanged, and style/size are preserved. Font availability is cached after GTK
starts; restart Anvil after installing the preferred font.

The configuration file is:

```text
${XDG_CONFIG_HOME:-$HOME/.config}/anvil/config.toml
```

Create the file safely with `anvil --init-config`, or start from
[`config.toml.example`](config.toml.example). The command refuses to overwrite
an existing file. The application watches the file: appearance, scrollback, key
bindings, and defaults for newly created panes are reloaded while it is running.
Some advanced options are captured when a pane is constructed, so restart
anvil after changing them for predictable results. Changing `terminal_mode`
affects new tabs and restored leaves; it does not replace an existing terminal
backend in place. Splitting always inherits the focused pane's backend, so a
later setting change cannot turn one side of an existing Block/VTE layout into
a different backend. Managed remote sessions stay on Block so their shell
integration and reconnect metadata remain available.

`-c PATH` / `--config PATH` selects an alternate file for the current process
and can be combined with a normal launch, `--doctor`, `--check-config`,
`--config-path`, `--init-config`, or config-backup recovery. `ANVIL_CONFIG`
provides the same process-local override. Separately,
`anvil --check-config PATH [--json]` validates exactly that file without
changing `ANVIL_CONFIG` or the active path.

Shell, Block, Unified and Chat use the same terminal palette. The built-in
themes are `dark` (also named `default`), `light`, `solarized-dark`,
`solarized-light`, `gruvbox-dark`, `gruvbox-light`, `dracula`, `nord`,
`monokai`, `tokyo-night`, `one-dark`, and `catppuccin-mocha`.
The Settings dialog exposes appearance, scrollback, terminal backend, block
density, command history, AI/Agent, notifications, and the OSC 52 clipboard
policy. Advanced rendering, remote, and keybinding options remain TOML-only.

The following environment variables override selected TOML values:

```text
ANVIL_MODE                 ANVIL_SHELL
ANVIL_CONFIG
ANVIL_THEME                ANVIL_FONT
ANVIL_FONT_SCALE           ANVIL_OPACITY
ANVIL_SCROLLBACK           ANVIL_HISTORY_PATH
ANVIL_COMMAND_HISTORY_PATH
ANVIL_TAB_PLACEMENT        ANVIL_BLOCK_COMPACT
ANVIL_AGENT_AUTO_APPROVE_READONLY
ANVIL_COMMAND_CORRECTION_ENABLED
ANVIL_FG / BG / CURSOR / CURSOR_FG
```

Advanced block-rendering and history tuning keys are documented in
`config.toml.example`.

### Configuration integrity

Every window records the exact bytes of the configuration it loaded. In-app
settings saves acquire an advisory process lock and compare that revision with the
current file before writing. If another anvil window or editor changed the file,
the stale writer is rejected instead of overwriting newer work; the file watcher
then reloads the newer version and the user can reapply the setting.

Successful saves use a unique sibling temporary file, `fsync`, atomic rename, and
a directory sync. Two known-good states rotate through `config.toml.bak` and
`config.toml.bak.1`. Invalid TOML or schema errors are never overwritten by the UI.
Configuration files may be owner- or system-managed read-only, but are rejected
when group or other users can write them; a writable config can select a shell
and startup commands, so anvil will not load or hot-reload it.
The lock anchor is `config.toml.lock`; it contains no configuration data and may
remain on disk while unlocked.

### Workflows

Workflow files live in:

```text
${XDG_CONFIG_HOME:-$HOME/.config}/anvil/workflows/*.{toml,yaml,yml}
```

Installed examples are read from
`${XDG_DATA_HOME:-$HOME/.local/share}/anvil/workflows/`; user workflows with
the same name take precedence. `ANVIL_WORKFLOW_DIR` adds higher-priority search
paths after the user config directory and before user/system data examples.
Workflow names are deduplicated in that directory-precedence order. Tags,
optional `shell`, and source-file metadata are retained. Workflows are reloaded
whenever the palette opens. An unchanged background refresh preserves the
current palette selection. When history or workflows arrive asynchronously,
the selected action is retained by identity if it still exists.

The format is not anvil's. Discovery, both parsers, validation and the template
engine are `jterm_core::workflows`, shared with the sibling jterm terminals,
which read the same library out of the same directories — so a file that loads
here loads there, and means the same thing. A minimal shared YAML workflow is:

```yaml
name: "Search text"
description: "Search recursively with ripgrep"
command: "rg {{pattern}} {{path}}"
tags: [search]
args:
  - name: pattern
    description: "Pattern to find"
  - name: path
    description: "Directory to search"
    default: "."
```

Press `Ctrl+Shift+M` or type `:` in the palette. Rendering a workflow inserts
the command at the prompt; it does not press Enter.

#### Arguments with no default are required

**An argument the file gives no `default` for must be filled in.** Leaving its
field blank and pressing Insert reports `missing values: <names>` in the dialog
and inserts nothing — it does not substitute the empty string. In the example
above, `pattern` is required and `path` is not.

That distinction is what `default` is for, so it cuts both ways:

- No `default` key at all — required. Blank, or only whitespace, is *unfilled*.
- `default: ""` — an explicit empty value. The field starts empty, renders
  empty, and is never reported as missing.
- Any other `default` — the field starts at that value. Clearing it by hand is
  a deliberate empty value and renders as one; it does not spring back to the
  default. The dialog has no revert control, so reopen the workflow to get the
  declared default back.

Before this, every field was pre-filled with `""` and blank meant blank:
`kill -9 {pid}` with an untouched Pid field was inserted at the prompt as
`kill -9 `. If you have workflow files that relied on that, add
`default: ""` to the arguments you want to keep optional.

#### Placeholders

Both `{name}` and `{{name}}` placeholders are accepted, including Unicode
names. Names are trimmed, so `{{ service }}` binds the argument named
`service`; for the same reason a declared `name` may not have leading or
trailing whitespace, and a file that declares one is rejected rather than
loaded with a row that can never bind. Double braces with no matching argument
produce literal braces, such as `{{a,b}}` → `{a,b}`; an unmatched `{{` is left
exactly as authored, so `awk '{{print $1}' {{log}}` keeps its awk program and
substitutes only `log`.

#### What is refused, and how you find out

Symlinked workflow *files* are not loaded: anvil opens candidates with
`O_NOFOLLOW`. Symlinking the containing *directory* still works, and is the
supported way to keep a library in a dotfiles checkout.

```sh
ln -s ~/dotfiles/workflows ~/.config/anvil/workflows            # scanned
ln -s ~/dotfiles/deploy.toml ~/.config/anvil/workflows/deploy.toml  # refused
```

A symlinked file used to be followed, parsed, and turned into a palette entry
that gets typed at a prompt; the sibling terminals refused it. If this removes
a workflow you were using, move the file into the directory or link the
directory instead.

A file that is refused for any reason — a symlink, a parse error, a validation
error, a special file, an oversized file — is skipped without disabling the
rest of the library, and anvil raises a toast naming it the first time that
happens ("Workflow file skipped — *path*: *reason*", or "N workflow files
skipped, including …"). The toast repeats only when the set of refused files
changes, so a broken file you have not fixed yet does not nag on every palette
open. `anvil --doctor` reports the same count alongside how many search
locations were readable, and an ordinary (unredacted) run names the first
rejected file and its bounded reason. Support-bundle diagnostics retain the
counts but redact that local path and parser detail.

Rendered commands containing line breaks or terminal control characters are
rejected by the shared review-only input boundary.
Each workflow file is limited to 256 KiB, directory/file/argument/tag counts
are capped, and rendered commands are limited to 64 KiB before insertion.
Special files are rejected without blocking. Display metadata and command
values containing control, invisible, or bidirectional formatting characters
are rejected so the palette cannot present a visually reordered command — as
are file names and parse errors on their way to a log line or a toast, because
whoever can write to a scanned directory chooses both.

### Remote hosts

A config file with no `remote_hosts` key gets two worked entries to copy from —
one ssh destination and one container — because the two mistakes the grammar
cannot forgive are invisible in an empty list: the port belongs in `ssh_args`,
never as `host = "box:22"`, and the login belongs in `user`, never as
`host = "root@box"`. An explicit list wins, `remote_hosts = []` included, so
hosts deleted in the settings dialog stay deleted.

The dialog (Ctrl+Shift+O → Remote Hosts) adds, edits and removes entries; the
pencil loads a host into the form below, and the fields it has no widget for
(`ssh_args`, `session`, `remote_shell`, `login_shell`, `multiplex`,
`deploy_artifact`) are carried through an edit untouched. To write them, edit
one or more `[[remote_hosts]]` tables by hand:

```toml
[[remote_hosts]]
name = "staging"
host = "server.example.com"
user = "deploy"
remote_shell = "bash -l"
ssh_args = ["-p", "22"]
login_shell = true
multiplex = true
```

anvil runs `ssh -t`, passes `ssh_args` before the target, and optionally uses
OpenSSH ControlMaster sockets. The custom `jsh` remote shell additionally
supports stable session IDs and block-aware reconnection; a regular remote
shell works as a normal interactive SSH tab.

The application repeats one host gate at the final argv boundary for fresh
connections, reconnects, workspace restore, and every remote-filesystem probe.
It enforces character and byte budgets, rejects visual-formatting spoofing,
checks the first-128 index boundary, and treats `ssh_args` as structured
OpenSSH options (`-p 22` and `-o Name=value` remain supported; a second bare
destination or premature `--` does not). Rejection is diagnostic and occurs
before a pane is replaced or a process is spawned.

#### Hosts that do not have jsh

Blocks, cwd tracking, exit codes, and the Commands timeline all come from jsh,
so a host with only `bash` on it opens as a plain terminal tab. `deploy` closes
that without anyone installing anything on the far side:

```toml
[[remote_hosts]]
name = "build-box"
host = "build.example.com"
deploy = "persist"      # "off" (default), "persist", or "incognito"
```

The tab then runs `jsh-remote.sh`, which places a verified static jsh on the
destination for the life of the session and removes it afterwards. Nothing edits
the destination's `.bashrc`, `.profile`, or login shell, and nothing needs root.

`persist` lets jsh keep its own dot-files and a cached binary in that account's
`$HOME`, so history survives and later tabs skip the transfer. `incognito`
sandboxes `HOME` for the session and deletes it on exit, which is what a shared
account needs. `remote_shell` is ignored when `deploy` is on — choosing the
shell is the launcher's job. A spelling neither this build nor the launcher
understands is a config error rather than a silent fall back to `off`, because
the difference between the modes is whether the destination gets written to.

#### Containers

`docker = true` makes `host` the name of a **running** container and the tab
connects with `docker exec` instead of ssh. `user` becomes the user inside the
container, and `deploy` works exactly as it does over ssh:

```toml
[[remote_hosts]]
name = "service"
host = "my-service"
docker = true
user = "devuser"
deploy = "persist"
```

`ssh_args`, `multiplex`, and `login_shell` mean nothing to a container and are
ignored.

`deploy_artifact` names a jsh built on this machine to push, instead of the
published release `deploy` would otherwise fetch:

```toml
[[remote_hosts]]
name = "service"
host = "my-service"
docker = true
deploy = "incognito"
deploy_artifact = "/home/you/jsh/target/x86_64-unknown-linux-musl/release/jsh"
```

Usually unnecessary: when the local jsh is a static build — which a Linux
install now is — the launcher lends it automatically, with no release lookup
and no network, and the destination runs exactly the version that sent it.
`deploy_artifact` remains for pushing a build *other* than the one you run,
such as an artifact from a branch. The path must be absolute, and the binary
must be one the destination can run; the launcher verifies the version banner
after it lands but cannot know which libc it was built against. Works for ssh
destinations too. Containers run as root unless told otherwise, and a jsh older than the
"root shell trusts the system helpers it could write" fix refuses `/usr/bin/git`
and `/usr/bin/bash` as untrusted helpers when euid is 0 — Git completion, the
Git prompt, and the `.bashrc` import all disappear inside the container while
working locally. Pair container tabs with a jsh that carries that fix.

#### Browsing remote filesystems

The sidebar file tree browses any configured host natively — no sshfs, nothing
to install on the far side. The location selector in the tree's header lists
`Local` plus every `[[remote_hosts]]` entry as `ssh: name` or `docker: name`;
switching re-roots the tree at that account's home directory. Listing and file
operations spawn the system `ssh` (BatchMode, 10 s connect timeout, `ssh_args`
honored) or `docker exec` and run a small POSIX sh probe on the far side whose
arguments are single-quote-escaped or passed as raw argv, so paths with spaces
or shell metacharacters survive the trip. A remote listing admits a name only
when its UTF-8 bytes can be reused exactly for the actionable path; malformed,
duplicate, and conflicting same-name records fail closed. The probe checks
symlinks before directories, so a link to a directory is shown as a file-like
leaf and cannot create an expansion cycle. It receives a hard 4097-record
budget, stops enumerating on the far side at that boundary, retains at most
4096 unique rows, and carries an explicit truncated bit back to the scan
consumer instead of silently treating the prefix as complete. Right-clicking a row offers New
File, New Folder, Rename, Delete (with confirmation), Copy, Cut, Paste, and
Refresh; the same menu works locally, and a successful operation refreshes
only the directories it touched, so unrelated expanded rows never collapse.
Refreshes are latest-wins per directory: an older remote reply cannot overwrite
a newer snapshot. Superseding a same-path request now retires it while it is
queued for a scan slot and cooperatively stops an already-running remote list
probe, including its process group. A non-root row removed while its request is
in flight is discarded instead of having its children merged into the root.
Surviving rows keep their loaded children and expansion; a same-name file ↔
directory type flip is replaced exactly, and surviving selection/cursor
identities are restored after reconciliation. Scans and mutations share 16
fixed workers behind a hard 128-job pending limit. Each immutable remote
authority is additionally capped at four running and 32 pending jobs.
Authorities round-robin inside the Interactive, listing, and bulk-transfer
lanes while those lanes retain weighted 4:2:1 admission, so one slow host cannot
occupy the queue or starve another; at most four background transfers run
globally. Cancellation physically removes queued work. The Files status
therefore distinguishes **Queued**, **Loading**, and in-place
**Refreshing**. An initial expansion failure leaves its lazy row retryable,
while a refresh failure leaves the last-good contents visible. Both expose a
focusable, accessibly labelled **Retry** button. Completed failures are bounded
to the newest eight and user-visible errors are allow-listed by category, so
SSH stderr, credentials, hostile control characters, and endpoint details are
kept in bounded logs rather than labels or toasts. Queue wait and running time
are observable without displaying authority details. Typed failures enter an
authority/path exponential cooldown; automatic expansion and TTL work respect
it, while an explicit Retry bypasses it once.

Successful listings record their completion time; loaded directory snapshots
become stale after 30 seconds or immediately when an exact file-operation
affected directory is invalidated. Re-expansion refreshes only that stale
directory. While Files is visible and the window active, a five-second tick
boundedly revalidates the root plus at most seven loaded expanded directories;
activation and reopening Files trigger the same check. Successful root
listings also populate an authority-bound eight-entry LRU used only as a safe
reconciliation seed, and exact operation directories invalidate it even if the
user navigated away before completion. Plain **F5** refreshes the root plus up
to 63 materialized expanded directories, and a row context-menu Refresh targets
that exact directory (or a
file's parent). F5 is accepted only while focus or the pointer is inside the
visible Files header, status, or tree; terminal-region F5 and modified F5
keystrokes continue to the terminal. Reconciliation clears only a vanished
selection/cursor and the drag-hover target, and advances a presentation
revision when rows actually change. Menus or confirmation dialogs captured
before that change are rejected, while a file operation already dispatched
against the validated backend can still settle and report its result.
Dot-prefixed entries are hidden by default; the focusable eye button reveals
or hides them instantly over the loaded model without rescanning or losing
loaded expansion state. The name filter composes with that preference.

The header has Back/Forward, Parent, filesystem Home, active-terminal-directory,
and clickable breadcrumb actions. Long breadcrumbs scroll horizontally within
the sidebar; keyboard focus reveals the current breadcrumb without expanding
the window minimum width. Location changes, Parent/Home, directory
activation, history, and typed paths are transactions: Anvil freezes the
authority, lists the absolute target, and commits the location/root/history
only after that latest request succeeds. A failure, stale token, or changed
authority leaves the old rows, expansion, and selection untouched. History is
success-only, bounded to 50 entries per authority, and Forward is truncated
only by a successful divergent navigation. **Ctrl+L** opens the absolute-path
entry; it rejects relative, dot-segment, oversized, control, and bidi/spoofing
text before any probe. Non-UTF-8 local paths are never copied lossily into the
actionable entry. **Alt+Left/Right**, **Alt+Up**, and **Alt+Home** invoke
history, Parent, and Home only while keyboard focus is within the mapped Files
region. Merely hovering Files never captures a terminal's Ctrl+L or Alt chord;
F5 retains its separate focus-or-hover refresh policy.

Files also follows an ordinary interactive SSH login launched in the focused
pane. Anvil uses the shared dedicated process observer to read the real
foreground argv from `/proc`; terminal text, OSC command strings, and generic
session-restore argv are never connection authority. It recognizes both a
direct interactive `ssh` and jsh's provenance-checked `jsh-remote.sh` launcher,
while refusing remote commands and options such as `ProxyCommand`,
`LocalCommand`, `-F`, and provider loading. A field-for-field compatible,
unique configured transport is preferred; otherwise the target becomes a
clearly labeled `(temporary)` location that is never written to `config.toml`.
When jsh proves its ControlPath, Files adds that socket only to an immutable
execution snapshot: stable profile matching and UI identity continue to use
the base target. An explicit `ssh -S …` or `-o ControlPath=…` is separated in
the same way; an observed live socket wins over a matching saved profile's old
socket, while that saved socket remains the fallback when the observed command
has none. The home probe, scans, file operations, clipboard, and transfers then
reuse the chosen authenticated connection. Saved and temporary authorities for
the same stable SSH namespace paste directly rather than relaying locally, and
Copy/Cut prefers the live endpoint from either side. The existing tree remains usable
while the remote-home probe runs. Only a successful probe from the
still-focused pane, with the same foreground base target, exact execution
overlay, and unchanged tree navigation and file-action revisions, switches the
root and reveals Files. A
late result after a pane change, SSH exit, user file action, or Local →
other-host → Local navigation is discarded. If Files is already on the same
target, a changed execution socket first passes the same staged probe; only
then is it refreshed and revealed without losing rows or the current directory.
Exiting SSH does not yank a tree the user is still browsing back to Local.
Password-only SSH cannot be borrowed from the terminal safely: when the
BatchMode sidecar cannot authenticate, Anvil preserves the old tree and offers
**Retry** alongside key/agent or saved-profile guidance. Automatic following
is disabled in safe mode.
Cloud-generated endpoint names are middle-ellipsized in the selector (keeping
the recognizable login prefix and provider-domain suffix), while the selected
entry's tooltip retains the complete safely rendered endpoint.

The terminal button in that header is in the normal Tab order and has an
explicit accessible action name. On `Local` it opens a normal local tab with
the current tree root as its initial working directory. On an `ssh:` or
`docker:` location it revalidates and connects the selected profile. A
temporary observed target opens a plain interactive SSH login through the live
socket when available, with no implicit remote jsh command. It deliberately
does **not** promise to start at the path
currently shown by the tree, because the remote shell/profile owns its startup
directory. Its
tooltip states that distinction before activation, and Enter or Space invokes
the focused button. If `remote_hosts` is reloaded or edited, a browsed remote
location follows only one field-for-field identical complete profile through a
reorder. An edited, removed, invalid, or ambiguously duplicated profile drops
the tree to `Local` and clears the old remote rows instead of reusing its index
for a different destination. Remote-home answers carry both the initiating
scan generation and complete profile, so leaving and later reusing the same
numeric slot cannot let an old answer replace the new host's root. Every
context-menu filesystem action is likewise bound to the generation, location,
and complete remote profile that opened the menu; New, Rename, and Delete keep
that same authority through their confirmation dialog. The header terminal
button and OS file drop capture the same click/drop-time authority before their
Relm messages are queued. A stale action is cancelled with a notice instead of
applying its old root or path to another backend.
The file clipboard follows the same exact-profile rule across a safe reorder
and gives every Copy/Cut action its own identity. Paste resolves the menu's
frozen token through the live reconciled clipboard, so an old menu cannot use a
later Copy/Cut. Slow rename, delete, or cut completion can consume only the
intent it started with; batch delete retires clipboard sources only for paths
actually removed. Batch cut removes only successfully moved sources from that
intent, including the committed prefix of a cancelled batch, and retains
colliding, unfinished, or source-delete-failed items for retry. Cut source
cleanup also keeps the original validated host snapshot for its entire
transfer. Background mutation and transfer callbacks settle that exact token
first, then publish progress, completion/error notices, and row refreshes only
while both the frozen tree authority and the transfer's monotonic identity are
still current; a newer transfer or an A-to-B tree switch suppresses every late
UI effect. Following an active remote tab's cwd uses the connection's immutable
complete configured profile (kept separate from learned/restored runtime
session state) and requires one valid exact match, so reorder remains safe but
a same-name replacement, edit, removal, or duplicate cannot redirect the tree.

Remote Files rename/move, copy, and directory-upload publication require Linux,
Python 3, and libc/filesystem support for `renameat2(RENAME_NOREPLACE)`. The probe
checks the destination filesystem before copying or accepting an archive and
fails closed if the primitive is unavailable; it never falls back to plain
`mv` or installs remote software. Browsing, creating an empty file, and
single-file hard-link uploads do not need Python. Helper process groups are
retired before their leader is reaped, and nonblocking pipe deadlines bound
cancellation even when an escaped descendant retains a descriptor.

Paste also works across locations. Copying or cutting on a host and pasting
locally downloads (labeled "Paste (download)"); the reverse uploads; pasting
between two different hosts relays through a staging file under the system
temp dir, inside an exclusively-created mode-0700 wrapper that retries occupied
names and verifies its held directory inode before cleanup. Files stream
through the probe (`cat`/`put` — the upload lands in a private same-parent
directory and is hard-linked into place without replacement), directories
stream as tar archives into private same-parent extraction directories before
atomic no-replace publication, and payloads are capped at 512 MiB with a 15-minute
overall timeout. While a transfer runs, a held toast reports throttled
progress ("Downloading name… 12.4 MiB", or "X / Y MiB" for single-file
uploads) and offers a Cancel action that kills the stream, removes the
partial temp file, and reports a neutral cancelled status rather than an
error. Destination preflight classifies links before directories and treats a
FIFO, socket, or device as occupied without opening it for a size read. A
destination that already holds the name is refused before
any bytes move, including when that directory entry is a dangling symbolic
link — directory uploads also validate the complete extracted root and make
the final no-replace publication the authoritative far-side collision check — a cut
across locations deletes the source only after the copy
landed, and partial transfers clean up after themselves. Names are validated
before any dialog is accepted, `/` can never be a delete target, and a stale
host removed from the config drops the tree back to `Local`. The context menu
also has Copy Path, which puts the row's full path — for remote rows the
plain remote path, ready to paste into the remote shell — on the clipboard.

Files and folders can also be dropped straight from the OS file manager onto
the tree: the row under the pointer (a directory, a file's parent, or the
tree root over empty space) is highlighted while hovering, and the drop
imports into it — copied recursively when the tree shows Local, uploaded
through the transfer machinery otherwise, with the same progress toast and
Cancel action. A drop is refused wholesale past 256 items or the 512 MiB
total (estimated with a bounded, symlink-free size walk), and per-item
failures — an existing name, an unreadable file — are summarized in the
completion toast without aborting the rest.

Local Rename and downloaded-file publication use Linux
`renameat2(RENAME_NOREPLACE)`: a destination created by another process after
the friendly existence check wins intact instead of being overwritten by the
commit. A kernel or filesystem without that atomic primitive fails closed
rather than falling back to a racy rename.
Transfer staging names are reserved owner-only with exclusive create before
their producer starts, so partial content is not published by a permissive
umask, and a planted hidden symlink is refused without touching its target or
leaving a child process to reap. The downloaded regular file retains that
owner-only mode when its staging inode is published. These private names have
a fixed-size basename independent of the transferred name, so a valid
filesystem-limit name remains transferable; occupied candidates are retried
without unlinking them or starting the producer, and cleanup verifies the
reserved inode before unlinking so a replaced candidate survives.
Remote regular-file uploads likewise receive bytes inside a private 0700
same-parent directory and publish the mode-0600 payload with an atomic
no-replace hard link. A destination created after preflight wins intact, and
cancel cleanup enumerates only the 32 candidates bound to that upload's unique
transfer token.
Remote directory uploads extract inside a private 0700 same-parent directory,
require exactly one matching non-link directory root, and then publish it with
an atomic no-replace rename. A destination created after preparation wins
without receiving any archive content; cancellation cleanup enumerates only
the 32 directories bound to this transfer and reports nonzero cleanup exits.
Downloaded directories are extracted into a private 0700 same-parent directory,
validated for one matching directory root, and only then published with the
same no-replace rename. A concurrently-created destination is never merged
with tar output or removed during cleanup. The staging directory keeps a
no-follow descriptor open, and recursive cleanup runs only while its path still
resolves to that held inode.

The tree multi-selects: Ctrl+click toggles rows, Shift+click extends a range.
A right-click inside the selection aims the menu at all of it (Delete reads
"Delete N items" and the confirmation names up to five); a right-click
outside collapses the selection to that row first. Copy, Cut, and Delete run
as one background batch that continues past per-item failures and reports a
summary, and a batch cut-paste deletes each source only after that item
landed. Rename, New File, and New Folder stay single-row operations and are
insensitive while multiple rows are selected; Copy Path with a selection
copies one full path per line. The magnifier in the header opens an inline
filter over the already-loaded rows — case-insensitive name matching that
keeps matches and their ancestors (auto-expanded), restores the previous
expansion when it clears, works identically over local and remote listings,
and never triggers a scan.

### AI

The Tasks panel shows visible tasks separately from search matches. **Clear
filters** resets search and status filters. If the selected task is hidden,
**Show selected task** restores its details while preserving the selection.
Press **Enter** in the search field to open the first matching task.
Status filters show how many tasks match the current search in each view.
**Agent terminal** and **Validation output** return to the task's existing
terminal or validation pane, including panes in another tab.
Closing a running local validation marks it cancelled, including when you
close a split or several tabs together. Closing a hosted validation view
leaves the hosted job running.
Failed and waiting tasks show a reason preview in the list, with bounded full
details available on hover.

AI surfaces are optional and can be hidden with `ai_enabled = false`. Provider
selection is `ANVIL_AI_PROVIDER`, then the `ai_provider` setting, then the
Anthropic default. Accepted values are `anthropic`, `openai-compatible` (or
`openai`), and `ollama`. `ANVIL_AI_MODEL` and `ANVIL_AI_BASE_URL` override the
matching TOML settings and provider defaults. `ANVIL_AI_API_KEY` overrides the
provider-specific `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, or `OLLAMA_API_KEY`.
Keep API keys out of the TOML file: either in the environment or in a private
key file. The Settings dialog's **API Key** row stores a pasted key as a
0600 single-line file — `ai_api_key_file` if configured, otherwise
`~/.config/anvil/ai.key` — and `ANVIL_AI_API_KEY_FILE` overrides the
configured path without ever being written back to config.toml.

AI network calls happen only after an explicit AI action, except the optional
review-first correction fallback after a narrowly classified failed command.
The persistent right-side **AI Chats** panel keeps a searchable library of up
to 50 conversations. **New chat** retains older conversations; each chat owns
its title, draft, selected-Block context, archive state, in-flight request,
Stop/Retry state, and streamed response. Chats can be renamed, archived,
unarchived, or deleted after confirmation. Switching chats never redirects a
background response, and a late response cannot recreate a deleted chat.

The panel divider, visibility, selected chat, drafts, retryable questions, and
bounded conversation snapshot survive a normal session restart. Press Enter or
Ctrl+Enter to send and Shift+Enter for a newline; IME candidate confirmation is
given first refusal. `Ctrl+Shift+Q`, or **Ask AI About Block** in a finished
block's context menu, attaches a visible, clearable bounded command/output
snapshot without replacing text already being edited. Optional recent shell
history remains an explicit per-request context switch.

Typing `?` in the command palette opens an inline, pane-bound suggestion card.
The request can be stopped or retried; a result can be copied, regenerated,
edited, or inserted at the prompt. Insert never presses Enter. The shared review
card shows a live risk label and rejects multiline, oversized, control, and
visually ambiguous edits.

The Shell Agent presents status and settings in a responsive inline dashboard,
while conversation events remain as separate Block-style cards after the
dashboard closes or **New task** resets model context. It proposes one command
per turn and only runs it after **Approve & Run**. **Insert only** leaves the
edited command at the prompt. Approval is bound to the current clean prompt,
the exact reviewed command, a one-shot local generation, and bash/zsh shell
integration authenticated by a private inherited-FD token. Anvil inserts the
approved text without Enter, reads the rendered editor back exactly (including
an empty suffix), and only then submits Enter separately. OSC 7771 proves the
integration consumed the token; token-bound OSC 133 start/completion IDs and
PTY foreground ownership correlate the lifecycle. If any proof changes, times
out, or is unavailable (including remote/Flatpak bridges), execution fails
closed instead of attributing a different command's result to the Agent.

`command_correction_enabled = true` (or
`ANVIL_COMMAND_CORRECTION_ENABLED=true`) enables suggestions for unknown
executables/packages, subcommands, and options. Target output is preferred,
then bounded local APT/PATH evidence, with AI as a strict-JSON fallback. An
unchanged, non-dangerous host-verified candidate offers **Run verified
command**; any edit, new risk, target-output hint, remote candidate, or AI
candidate immediately uses **Insert for review** instead. Nothing runs or is
inserted automatically. The option defaults to true and is available in
Settings and the Agent dashboard; `--safe-mode` suppresses it.

Only the local stages run on consent you have already given by enabling the
feature. The AI fallback sends the failed command, the working directory and a
bounded terminal-output sample off the machine, so it additionally requires
`ai_share_command_context = true` — the same switch Codex tasks and the AI
palette honour. With it off (the default), a correction is offered from local
evidence or not at all.

This is a change in behaviour, and the largest one on this surface: correction
defaults to on, so with the shipped default of consent off, failures that only
the model could answer previously produced a card and now produce nothing. If
you relied on AI corrections, set `ai_share_command_context = true`.

Two further limits changed with it. An automatic helper is resolved through the
family's one trust predicate, which requires every path component to be
system-owned — or owned by you and not self-writable — and writable by neither
group nor others. A binary owned by a *third* user found earlier on your `PATH`
is therefore never executed; on a machine whose only usable helper was such a
binary, the `PATH` and APT evidence it produced disappears and only
target-output corrections remain. Conversely, anvil running as root (a
container, or `sudo anvil`) produces APT- and `PATH`-verified corrections again.
And a card is raised only for a command whose exit status the shell itself
reported, so an interrupted or force-closed block — where the classifier could
be reading the previous command's scrollback — no longer raises one, and
dismisses any card still standing for an older command in that pane.

The legacy `agent_auto_approve_readonly` /
`ANVIL_AGENT_AUTO_APPROVE_READONLY` setting is accepted only for migration and
is always normalized to false. Every Agent proposal requires explicit approval.

See [`docs/SMART_COMMAND_CORRECTION.md`](docs/SMART_COMMAND_CORRECTION.md) for
the correction boundary and
[`docs/AI_AGENT_ACCEPTANCE.md`](docs/AI_AGENT_ACCEPTANCE.md) for manual
acceptance checks. The shared behavior boundary between this Relm4 frontend and
Forge's GTK4 frontend is recorded in
[`docs/FRONTEND_PARITY.md`](docs/FRONTEND_PARITY.md).

### ASCII organism

The local ASCII organism is enabled by default in open and new local
Block/Unified panes. Set `ascii_organism_enabled = false` to disable it.
There is one companion per GUI. Switching blocks, splits or tabs transfers its
single visible body; inactive panes never keep another card or avatar. Its
ambient habits, continuous state, greeting cooldown and conversation voice
belong to the window. The old always-present organism card is removed; details
are available through **Inspect ASCII companion**.
It reacts only to content-free command lifecycle facts,
focused-pane presence, elapsed time, exit status/duration, and Agent state; it
does not run commands, use an LLM, or persist command/output text. Its bounded
memory lives under `${XDG_STATE_HOME:-~/.local/state}/anvil/` and is flushed on
normal shutdown through the same durable persistence worker as other local
state.

`ascii_organism_motion = "full" | "calm" | "static"` selects animation and
spatial behavior. Omitting it follows the desktop animation preference.
Settings exposes the same four choices as Forge: Automatic, Full, Calm, and
Static. Settings and configuration reloads apply immediately to existing local
Block/Unified and traditional VTE panes. Turning it off hides the companion and
stops that pane's animation timer; re-enabling reuses its existing widgets.
While disabled, Agent phases do not change the companion's life state or queue
reactions to replay when it is enabled again.

Traditional VTE has partial, display-only support: a neutral five-character
companion sits outside the terminal grid, alongside a short capability label.
Use the command palette's **Expand VTE neutral companion** or **Collapse VTE
neutral companion** action to choose a full three-line neutral pose or the
original compact glyph. The choice belongs only to that open pane; new panes
start compact and no shortcut or saved preference is added. A stale palette
action never changes a different pane.
Full uses the shared renderer's animation; Calm and Static hold a still frame.
Expanded presentation reserves the native font's three-line envelope. In a
narrow or clipped pane it shows the complete compact glyph when that fits,
otherwise hides the decoration without collapsing its reserved space.
Sent input briefly hides the decoration; focus loss hides the entire companion
row so inactive splits do not retain duplicate labels or empty companion slots.
Fully clipped, hidden, inactive, closed, and disabled panes stop their animation
source. A passive observer of existing native paints checks clipping changes;
it does not request additional frames, and recovery may wait for the next paint.
A resize or font change may briefly clip a frame before the display settles.
Command activity and alternate-screen state cannot be verified through the
supported VTE API, so hover greetings and Hello are unavailable in this mode.
Settings and the card's accessible description explain this limitation.

The following interactions and lifecycle expressions apply to Block/Unified.
Pause the pointer near a visible resting body for 600 ms for a quiet two-second
hello. Split panes share an eight-second cooldown. This passive observer never
consumes clicks, selection, or keyboard focus; typing, real work, focus transfer,
fullscreen apps, or changed geometry cancel a pending greeting. Busy/reaction
poses stay undisturbed. Calm uses a still acknowledgment; Static displays the
same unique body at frame zero without hover gestures. Greetings do not change
physiology or durable memory.

Settings also offers eight explained poses and a preview-only Say hello button,
even while the live companion is off. Previewing never runs terminal commands or
changes its memory. Hiding/closing settings stops every preview frame source.

The command palette's **Inspect ASCII companion** action opens a snapshot of
the window's companion and this pane's observed context: its pose explanation, command activity,
last reaction, unresolved work, growth, and eight named state levels. These
levels describe the simulated companion, not the user. The snapshot uses no
polling or animation source, changes no life or memory state, and remains
readable without retaining a closed pane. Reopen it to refresh. The optional
`[keybindings] inspect_ascii_organism = "F10"` binding has no default chord.
The inspector is text-only and offers **Say hello**, **Keep me company**,
**Tell a story**, and **Take a break**. These use authored local replies with a
stable temperament and a window-wide story cursor; they never send terminal
input or call an agent. Replies use the activity snapshot taken when opened.

**Gentle break reminders** is an optional saved preference
(`ascii_organism_care_enabled = false` by default). It counts recent human input
in the foreground window, waits for an idle visible body, then offers an
occasional water, stretch or screen break through an ordinary toast. **Later**
snoozes for 20 minutes; **Take a break** resets the work interval. Background
splits, typing, running commands, fullscreen applications and modal UI do not
receive prompts. Static motion still supports explicitly enabled text reminders.
Traditional VTE explains its neutral-display capability instead of inventing
command outcomes. Live watch captions now explain output rhythm for both human
commands and Shell Agent work; quiet output explicitly remains unfinished work.

Lifetime growth is now visible as well as named in the badge: juvenile bodies
use rounder ears, larger eyes, and quicker micro-motion; adult keeps the
canonical silhouette; seasoned gains a notched ear and a slower cadence. These
layers preserve every pose family's exact bounding box and never change the
semantic strength of a failure, recovery, or push reaction.

While a command runs, only output-activity timestamps—not bytes, lines, ANSI,
or command text—shape its watch rhythm. The most recent three pulses inside
roughly 1.2 seconds read as busy; roughly three quiet seconds, including a
command with no output yet, read as waiting; returning output gets a brief
0.9-second acknowledgement. These volatile rhythms never infer a result or
enter memory. Full motion also connects selected semantic pose boundaries with
four fixed-envelope frames; Calm snaps to the target and Static remains
card-only. Typing, alternate-screen entry, and fail-closed sizing always
preempt the bridge.

A familiar canonical repository acquires a process-local preferred nest side
and walking-route offset. An unfamiliar checkout may receive one short
post-settle exploration when no higher-priority vigil conflicts; otherwise it
is dropped rather than replayed. No path is displayed, sent to the reducer, or
persisted. A window/session attention arbiter similarly admits optional
failure/vigil expression before closure/recovery/push, then command-rhythm
changes, then greetings and remembered insights. Admitted expressions own a
shared focus window and cue-local cooldown; suppressed ones are dropped without
a pending queue, while durable `[!]`, `[!!]`, `[ok]`, and `[?]` facts remain.

### Notebooks

Activating a `.jtnb.md` file in the sidebar opens the notebook viewer. The
suffix is matched case-insensitively (`Demo.JTNB.MD` counts). Ordinary files
still insert a quoted path on left-click; a notebook's path can be inserted
from **Insert Path in Terminal** on the tree's context menu, which also
offers **Open Notebook**. Markdown
is intentionally minimal. The viewer does not edit or save cells; **Open in
Editor** hands the file to the desktop's default application. Unlabelled,
`shell`, `bash`, `sh`, `zsh`, `fish`, `pwsh`, and `powershell` code fences get
Run, Stop, and Copy controls. Other languages (including `python`) are
preview-only and normally offer Copy. Unlabelled
and `shell` cells use anvil's configured shell (with the same safe fallback as
new terminal panes); explicit fences use the named interpreter. Run All executes
runnable cells sequentially, while Stop All
terminates the current run and clears its queue. Every run gets a separate Unix
process group, so Stop, Stop All, and closing the viewer terminate descendants
as well as the interpreter. stdout and stderr remain separate, combined output
is bounded to 256 KiB, and cells run in the notebook's directory, isolated from
the active terminal but not sandboxed from the system.
Notebook files are regular UTF-8 files capped at 1 MiB; segment and executable
cell counts are capped independently. A cell larger than 256 KiB or containing
hidden/bidirectional or unsafe control characters remains visible (with unsafe
characters marked) and has no Run action. Copy keeps the original source
except for cells containing a NUL byte, where it is disabled to prevent a
partial copy. In cell output, `␀` marks a NUL byte so the text on both sides
remains visible. Each NUL counts as one byte against the output limit.

Each cell displays up to 256 KiB of raw output shared across stdout and
stderr. If the limit cuts a UTF-8 character in half, the viewer shows a
replacement character before the truncation notice. The command can keep
running and writing output after the limit. Anvil drains the pipes and
reports the exit status without displaying the excess data. Scroll up to
read earlier output while a cell runs. Scroll back to the bottom to follow
new output again.

The viewer normally wraps at word boundaries. On very long lines (over
8,192 characters in the text buffer) it wraps between characters to keep
large unbroken output responsive. Wrapped output shows only the hyphens
in the original text. Selecting and copying keeps the original line breaks.
On Pango versions before 1.58.3, the viewer also breaks very long lines
into smaller layout runs to prevent a full 256 KiB line from appearing blank.

The installer provides a walkthrough at:

```text
${XDG_DATA_HOME:-$HOME/.local/share}/anvil/notebooks/welcome.jtnb.md
```

## State and diagnostics

anvil writes one session snapshot and companion lifetime owner lock per
process:

```text
${XDG_CONFIG_HOME:-$HOME/.config}/anvil/tabs.<uuid>.state
${XDG_CONFIG_HOME:-$HOME/.config}/anvil/tabs.<uuid>.lock
```

It records tab titles, pane layout, working directories, and restorable
foreground commands. On startup, anvil leaves live windows untouched and
atomically claims the newest valid snapshot whose owner lock is no longer held.
Live GTK state is captured quickly on the UI thread; JSON encoding, atomic
replacement, file and directory sync, and cleanup run on a bounded coalescing
session worker, with the newest pending snapshot winning for each window. Its
dedicated lane prevents a slow history or organism write from delaying the
final workspace checkpoint during shutdown.
Snapshot publication and cleanup share a directory protocol lock so a
partially published owner cannot be mistaken for an exited process. The legacy
`tabs.state` and `tabs.<pid>.state` names are still accepted; PID snapshots are
retained conservatively when their owner cannot be proven dead. Corrupt
snapshots are retained for inspection inside the 32-snapshot recovery window
instead of being deleted on parse failure. A versioned replacement records the
snapshot it supersedes, so a crash between publishing the new checkpoint and
cleaning the old claim cannot revive stale state; closing the final tab writes
a durable empty tombstone for the same reason. Restore and save both enforce a
4 MiB payload budget, at most 32 tabs, 16 panes per tab and 64 panes total, plus
bounded argument counts and lengths for recognized replayable commands. These
structural limits are enforced while the workspace grows, before an
unrestorable layout can be created. If individually valid optional AI or command
state would push the aggregate snapshot over 4 MiB, anvil keeps the tab/pane
workspace and retries without that optional payload. The
state directory is owner-only (`0700`), and snapshots and locks are `0600`.
Inspect the newest snapshot with:

```bash
./scripts/show-state.sh
./scripts/debug.sh info
```

Logging accepts plain levels and target-specific directives. `ANVIL_LOG`
takes precedence over the standard `RUST_LOG` variable:

```bash
ANVIL_LOG=debug anvil
RUST_LOG='warn,anvil=debug,anvil::session=trace' anvil
```

Configuration recovery files live beside `config.toml`: two rotating backups
(`config.toml.bak` and `config.toml.bak.1`) plus `config.toml.before-restore`
when the recovery command replaces a live file. They are private user files and
can contain the same paths or remote profiles as the main configuration.

Command-only history is enabled by default at
`${XDG_STATE_HOME:-$HOME/.local/state}/anvil/history.jsonl`. It stores the
command, working directory, exit status, and completion time, but not terminal
output. Set `command_history_enabled = false` to disable it or configure an
absolute `command_history_path`. Disabling the index keeps the file in place.
Changing the active path closes the palette and withdraws permission for
pending chat questions to attach recent commands. Live terminal commands
can still appear in the palette. Reads, appends, compaction and shutdown flush
are size-bounded and serialized across processes. Malformed or unterminated
records are skipped without allowing unbounded allocation.

Each launch is an independent application instance with its own snapshot, so
concurrent windows no longer overwrite one another. Session restoration is
still recovery state rather than durable project storage.

## Security and privacy

- Shell commands have the same permissions as anvil. Review commands inserted
  by workflows, history, notebooks, remote profiles, or AI before running them.
- `startup_commands` executes automatically in every new tab. Keep it limited
  to commands you trust.
- Session restoration can replay recognized foreground commands such as SSH or
  container sessions. Remove saved snapshots with
  `scripts/debug.sh clean-state` if that is not desired.
- OSC 52 clipboard writes are disabled by default. Enable
  `allow_remote_clipboard_write` only for trusted local and remote programs.
- Long-command notifications can expose the first line of a command on the
  desktop notification surface; set `notify_long_blocks = false` on shared or
  locked-down desktops.
- Configuration backups, session state, command history, and block history may
  contain remote profiles, commands, output, and local paths. Protect or delete
  those files before sharing diagnostics. `--check-config` and the support bundle
  report only schema issues and metadata, never configuration values.
- Shell integration modifies prompt/pre-exec hooks. Review the script and test
  it with heavily customized shell frameworks.
- AI context leaves the machine when a cloud provider is selected. Use Ollama
  or disable AI when terminal content must remain local.

## Repository layout

```text
src/                         application and terminal backends
scripts/shell-integration/   OSC 133 / OSC 7 shell hooks
scripts/workflows/           example workflow definitions
scripts/notebooks/           example runnable notebook
data/                        desktop entry, AppStream metadata, icons
packaging/                   Flatpak manifest and release installer
```

Use `cargo fmt`, `cargo clippy --all-targets`, and `cargo test --all-targets`
before submitting changes.

## License

anvil is dual-licensed under **MIT OR Apache-2.0**; pick either at your option.
Full texts are in [`LICENSE-MIT`](LICENSE-MIT) and
[`LICENSE-APACHE`](LICENSE-APACHE). Contributions are accepted under the same
dual terms.

### Source install upgrades

`./scripts/install.sh` installs the executable to `~/.local/bin` by default.
`--prefix PATH` selects `PATH/bin`; `--bin-dir PATH` overrides only the binary
directory. Existing binaries are replaced atomically.

The configuration is installed to `${XDG_CONFIG_HOME:-$HOME/.config}/anvil/config.toml`.
A missing config is created from the bundled defaults. An existing config
without an installation record is adopted unchanged. The installer records its
template beside the config in `.config.toml.installed-defaults`; subsequent
installs compare the old and new **template fields**, including nested tables.
Changes only to values, comments, ordering, or array lengths keep the config
byte-for-byte and create no backup. Optional sections, custom colors, and fields
materialized by the running application do not count as a template update.
Added, removed, or renamed template fields trigger a private
`config.toml.backup.<unique suffix>` copy and atomic replacement with the new
defaults, unless the current config already has the new fields. The template
record advances only after a successful update. Copy selected custom settings
back from the backup after a field change, or use `--no-config` to skip both
config and template-record updates.

Comparison uses Python 3.11+ `tomllib`, or `tomli` on older Python 3 versions.
If the parser is unavailable or either file cannot be parsed, the installer
reports the reason and keeps the existing config. Symlinked configs are left
unchanged. `--dry-run` does not write binaries, configs, or backups.

An already-running terminal keeps its current process; restart it to use the new
binary and configuration. If an older copy comes first in PATH, the installer
prints the conflicting path.


### Agent management

Open **Agent Sessions** using the grid button in the top bar,
**Ctrl+Alt+Shift+G**, or the command palette. The `open_agent_sessions`
keybinding (also accepted as `agent:sessions`) can be rebound in configuration.
This manager discovers existing Codex and Claude CLI history across projects,
including custom `CODEX_HOME` and `CLAUDE_CONFIG_DIR` locations. It is separate
from the isolated-worktree Tasks dashboard and does not require an API key.

The **Agent Manager** adds quick views for active conversations, recorded input
requests, observed live CLIs, pins and local archives. Choose a project and its
subdirectories, give conversations local names and tags, or archive and restore
them without changing provider history. **Save** and **Revert** act on the selected
conversation; unsaved drafts survive row changes and background refreshes.
Saved organization is shared with Forge, Ember and Frost on the same account.

Search by project, title, session ID, branch, or conversation preview; combine
provider and recorded-state filters. Aliases and tags are searchable too:
`provider:codex tag:review`, `title:"release plan"`, `project:/work/repo` and
`-tag:done` can be combined. Invalid queries explain what needs correcting.
Select a conversation to inspect its
original directory, branch, recent text and exact resume command, then choose
**Resume in New Tab**. The provider receives an argv directly in a conventional
PTY at the original project directory. Selecting a session already opened by
this window focuses its existing terminal. Missing directories and archived
sessions show an explanation instead of launching in the wrong project.

Discovery runs on a bounded background worker and refreshes while the manager
is open. Transcript states are labeled as *last recorded*; they do not claim a
process is still alive. No provider is started until explicit confirmation.

The **Tasks** panel adds Attention, Recent, Oldest, Title and Project sorting,
plus **Next needs you** navigation across the visible tasks. Filters and sorting
preserve task identity and follow-up drafts. See the
[Agent management guide](docs/agent-management.md) for the workflow, search syntax
and storage compatibility details.

**New task** now creates work directly from a project, with a multiline goal,
provider choice and an optional explicit validation recipe. Worktree preparation
keeps the form and draft available until registration succeeds. **Details**
shows the real repository, runtime and validation state; authored work without
a validation recipe uses the explicit **Accept reviewed work** action. Native
Codex, Claude and Kimi start through the existing consent and approval gates.

In Agent Manager, independent checkboxes support atomic batches of up to 256
sessions: pin/unpin, archive/restore and add/remove one tag. The selected,
visible and hidden counts make filtered selections explicit. Failed writes
retain the selection and drafts, and organization never starts a provider.

Resuming a conversation that another CLI is still running asks for **Resume
anyway** before a second process is started. Background refreshes never move
your selection, and **Copy command** copies the exact resume command. In the
Tasks panel, **Hide** keeps the worktree and **Hidden tasks (N)** restores a task
to its previous state; the top-bar Tasks button shows how many tasks need you.

Cargo, Nix and Flatpak resolve the same exact `jterm_core` Git revision recorded
in Cargo.toml and Cargo.lock. No sibling checkout or source archive is a default
build input. Explicit local candidates use the core repository's
`scripts/family-cargo.py`; archived `packaging/jterm-core-*` files retain their
historical provenance. Repinning requires the matching Nix source-tree hash and
regenerated Flatpak Cargo sources. This architecture candidate does not claim a
completed shared terminal runtime or native visual acceptance.

Resume resolves the CLI executable and its runtime when activated, including
Node installations managed by NVM when a desktop launcher supplies a minimal
`PATH`. The resolved runtime search path applies only to the new CLI process.


### Codex IDE 的对话导航、查找与草稿

点击左侧活动栏搜索下方的 **Codex IDE** 对话图标，选择并确认本机项目目录。折叠标签侧栏后，该入口仍可使用。
也可按 `Ctrl+Shift+P`，输入 `codex ide`，选择 **Show Codex IDE**。可自定义快捷键 `open_codex_ide`。搜索 `codex cli` 则定位到 CLI 会话列表。
项目标题栏的 **提问目录** 显示已加载、已确认的提问总数。打开目录，按编号和摘要直接跳到某一问，
也可以用 **上一问** 和 **下一问** 逐条定位。上滚阅读或定位到提问后，
流式回复不会把你拉回底部。出现 **有新消息 ↓** 时点击该按钮，或随时用 **回到最新** 恢复跟随。
加载更早记录会保留当前阅读位置。查找期间，从目录选择提问会退出查找。

打开 **会话文件** 可按路径筛选已加载消息中的项目文件引用，最近提到的文件排在前面。
同一文件在每条消息中只计一次，最多收录最近 256 个文件，每次显示前 48 条匹配。
多次提及时，编号从最早的 1 开始，默认选中最新消息。用 **上一处**、**下一处** 选择，再点 **定位** 跳到原消息。
筛选和流式更新会保留手动选择，原消息移出记录后回到最新一处。
**插入** 把相对路径追加到草稿，**预览** 在确认后读取本地文件，只使用所选消息提供的行列位置。
索引只使用已有引用，不扫描磁盘。**变更记录** 表示 Codex 在文件变更操作中提到了该路径，不能据此认定磁盘内容已经改变。

**补充本轮**　当 Codex 仍在工作时，在消息框里输入补充说明，点击 **补充本轮**，即可把文字交给当前回合。
只支持不带附图的纯文字，最多 64 KiB。等待审批或上次补充确认时不能继续提交。按 `Ctrl+Enter` 不会补充本轮。
送达确认前可继续编辑。服务端确认后仅清除同一会话中保持原样的草稿。新编辑内容、附图、被拒绝或未确认的草稿会保留，重发前请核对会话记录。

**按提问回看变更**　在 **会话文件** 里选择 **按提问**，可以追溯同一文件在哪几轮出现过变更。
列表按最近提问在前显示原编号、摘要和文件数。输入关键词可查提问全文和相对路径，忽略大小写。
匹配提问时显示该问的全部收录文件，仅匹配路径时只列出命中的文件。每页最多 48 个位置，可翻页。
点 **看提问** 跳到原文，点 **看变更** 展开该问中该文件的最后一条变更记录。点 **返回变更** 或按 `Esc` 可回到原筛选和页码。

列表只使用已加载、已确认的提问和已收录路径对应的文件变更记录。没有对应提问的早期记录会略过，可尝试加载更早的对话。
浏览不会读取磁盘或修改已选位置、草稿和已阅进度。要标阅或批注最新变更，请切回 **变更记录**。

输入 `#3` 可只看第 3 问。输入 `#3 src/` 则只匹配该问的文件路径，即使提问正文含有 `src/`。编号跟随当前提问目录，加载更早记录后可能变化。用 `##3` 搜索字面内容 `#3`。
筛选只命中部分路径时，点 **审查匹配** 可将该问跨页匹配的文件加入只读审查草稿，排除筛选隐藏的文件。

点 **整组审查**，可将该问的全部收录路径一次追加到只读审查草稿，包括其他页和筛选隐藏的路径。按钮数字表示文件总数。
草稿保留原文，追加提问编号、审查要求和路径，不带入提问正文或差异，不自动发送。相同请求已在草稿中或追加后超限时不重复写入。

**跟踪审查进度**　在 **会话文件** 中选 **待审查**，可跨提问查看尚未标为已阅的变更文件。
点 **看变更** 直接展开该文件最近一次变更记录，保留你手动选择的引用位置。
读完点 **未阅** 标为 **已阅**，可在 **变更记录** 中再次点击撤销。进度按全部已收录的变更文件计数，不受路径筛选限制。

已阅标记只保存在当前会话窗口，不会批准操作或改动文件。关闭菜单后标记仍保留。
同一文件有新变更、对应记录的内容或状态更新、记录移出索引时，该文件需重新核对。

**连续审查**　点击进度旁的 **下一未阅**，按会话文件列表顺序循环展开每个未阅文件的最新变更。
范围覆盖全部已索引文件，包括当前筛选和显示范围之外的文件。一次变更涉及多个文件时，审查栏逐一显示对应的相对路径。
在审查栏点 **标为已阅** 或 **撤销已阅** 可手动更新进度，点 **下一未阅** 继续，点 **退出** 收起审查栏。
跳转会保留筛选、勾选和引用位置，不会自动标为已阅、读取本地文件或批准操作。当前记录更新或移出后，审查栏会收起。

还有其他未阅文件时，点 **已阅并下一项** 可标记当前文件并直接展开下一份未阅变更。
最后一个文件点 **标为已阅** 即可完成，审查栏会停留在此处，方便撤销。

点审查栏的 **批注** 可直接编辑当前文件的批注，即使该文件不在筛选结果里。保存或取消后回到审查栏，草稿和已阅进度保持不变。
若编辑期间变更内容已更新，请核对新版本后点 **确认并保存**。输入法组字时，按 `Esc` 只取消组字。
编辑批注时按 `Esc`，松开后收起面板，未保存的内容会保留在当前会话。

**逐文件批注**　在变更记录下点 **批注**，输入多行文字并保存。每个会话最多给 32 个文件各写 2,000 个字符。
切换到 **已批注** 可按批注正文或相对路径筛选，批注、按提问和常规路径列表分别保留筛选条件。点文件下方的 **已批注** 可修改或删除。
点击 **批注追问**，按首次保存顺序把全部有效批注和对应路径追加到草稿。
这一步保留原草稿、批注和已选行列，不读取文件、不发送消息，也不会批准操作。超过草稿上限时不会插入部分内容。

文件变更更新后，旧批注会显示 **待核对**，重新确认并保存后才能加入追问。变更移出索引后仍可以在 **已批注** 中复制或删除旧批注。
**切换对话继续审查**　同一项目窗口会在内存中保留当前对话和最近离开的 8 个有审查记录的对话。历史列表以 **【审查】** 标出可找回记录的对话。
返回时，只有首批历史中已完成且完整匹配的变更才会恢复已阅和有效批注。记录缺失、差异截断或版本变化时，旧批注会进入 **待核对**，已阅会取消。
稍后加载更早的历史不会自动确认旧批注。请核对后重新保存批注并手动标阅。
切换前请先保存正在编辑的批注，未保存的编辑和文件选择不会随对话恢复。归档当前对话、超出保留数量或关闭窗口会移除相应记录。重要内容请提前复制清单或原文。

**复制清单**　点击已阅进度旁的按钮，把全部已索引变更文件的 Markdown 审查清单复制到系统剪贴板，包含筛选外的文件。
清单按文件列表顺序列出相对路径、已阅勾选框和有效批注，待核对批注只统计跳过数量。清单不附带差异、执行记录或会话消息。
复制不会改动已阅状态、选择或草稿。对外分享前请检查自己写下的批注。

**跨文件审查**　在 **会话文件** 中选 **本轮变更**，勾选实现文件，再切回 **全部** 补选测试文件。
**本轮变更** 只列出最近一次已确认提问后有变更记录的文件，待发送的提问不计。**变更记录** 覆盖整个已加载的会话。两种筛选都保留文件的所有提及位置。
每个文件可选一处。勾选会锁定当前消息和行列，取消勾选后可另选位置。
**选本页** 按显示顺序补选，合计最多 32 个。切到 **已选位置** 可按选择顺序核对整份清单，此时路径筛选暂停生效。

**插入所选** 把全部已选位置追加到现有草稿，包含被筛选隐藏的文件。**审查草稿** 还会请 Codex 按严重程度检查正确性、回归风险和测试缺口。
两者都保留附件，不读取文件、不发送消息。审查指令不会改变执行权限，需要限制写入时请在发送前选 **只读**。
追加成功、点击 **清空** 或切换会话会清空选择。关闭菜单会保留选择。原消息消失或引用位置变化时，对应选择自动移除。

点提问旁的 **复用** 可把原文追加到草稿，点回复旁的 **引用** 可插入当前回复的 Markdown 引用。
代码块旁的 **引用代码** 只插入这一段，自动添加 Markdown 围栏并留出空行供你继续输入。
这些操作保留草稿和已有附图，不带入历史附图，不执行代码或自动发送。追加后若超过 128 KiB，草稿保持原样。

在消息框按 `Ctrl+V`，可把剪贴板里的 PNG、JPEG、WebP 或 GIF 附到当前草稿。普通文本仍按原样粘贴。
点击附件上的 **×** 可移除。每条消息最多 8 张图，粘贴的图片合计不超过 8 MiB。只有发送时才会把图片交给 Codex，无需在项目中保存截图。

模型菜单按本机 Codex 返回的能力列出推理档位。支持时可直接选 `max`、`ultra`、`persistent`。
空闲时可在 **附图** 旁选择 **只读**、**工作区写入**（默认）或 **完全访问**，从下一条消息起生效。
完全访问需要再次确认，允许 Codex 读写项目外文件、联网并执行命令，无需逐次批准。新建或恢复其他对话会退出完全访问。
权限选择不会修改全局配置，也不能覆盖组织或操作系统的限制。

在状态行可选择模型和推理强度。收到进度更新时，点击 **计划** 或 **思考** 展开滚动查看详情。
有审批请求时，可在审批区单独滚动核对完整请求（JSON），包括长命令的末尾。**拒绝** 和 **仅允许本次**
只处理当前请求，下一条需重新核对并单独操作。

点击 **查找消息** 或按 `Ctrl+F`，按文字查找已加载的消息、代码和操作详情。范围默认是 **全部**，
也可以只看 **提问**（已确认）、**回复**（含计划）、**操作** 或 **变更**。匹配不区分大小写。
选 **变更** 可直接在已加载的文件变更记录和差异预览中搜索，跳过普通回复和命令输出。

用 `Enter` / `Shift+Enter` 或 `F3` / `Shift+F3` 逐处定位。同一条回复里的正文、引用和代码都可逐处查看。
例如代码块里有五处 `timeout`，按 `F3` 可依次跳到每一处。重复显示在操作详情开头的标题只计一次。
在查找框按 `Alt+↑` / `Alt+↓` 可跳至上一条或下一条匹配消息的首处，按 `Alt+Home` / `Alt+End` 跳至首末处。
切换范围或加载更早的记录时，仍匹配的消息会保留当前命中序号。

输入 `#3` 可逐条查看第 3 问及其回复和操作。输入 `#3 src/main.rs` 只在这一问中查找路径。
用 `#last` 或 `#last 失败` 跟踪最近一条已确认的提问，还可以配合 **变更** 等范围缩小结果。
编号和已加载的提问目录一致，加载更早记录后可能变化。用 `##3` 或 `##last` 查找字面内容。

点 **定位原文** 或在查找框按 `Alt+Enter`，即可退出查找、暂停跟随并停在命中处。定位到操作时，该操作会保持展开。
清空查询或按 `Esc` 关闭查找会还原阅读位置和临时展开的操作。关闭查找或切换会话后，范围恢复为 **全部**。
查找不会发送草稿、处理审批或中断回合。

**筛选历史**　输入会话标题或 ID 的一部分，或用 `@review` 找带 **【审查】** 的会话，用 `@draft` 找带 **【草稿】** 的会话。
用 `@work` 一次找出带任一标记的会话，用 `@both` 只看同时带两种标记的会话。
可以在一个前缀后加空格和关键词，例如 `@work 支付` 或 `@both abc123`。匹配忽略大小写和首尾空白，只搜索标题和 ID，不搜索批注或草稿正文。
前缀开头多写一个 `@` 可按字面搜索，例如 `@@work` 搜索 `@work`，`@reviewed` 等较长单词直接按原文搜索。
筛选时保留 **新对话** 入口。当前会话不在结果中时，下拉框会显示 **当前对话（列表外）**，仍可继续编辑原草稿。

未发送的文字和图片附件会按会话保存在当前项目窗口的内存中，切回即可继续编辑。
历史列表用 **【草稿】** 标识其他会话中尚未发送或需要找回的内容，新对话也有独立草稿。
发送后可立即编辑下一条，包括在回复和等待审批时引用、复用或附图。要另开一轮，请在本轮结束后手动发送。符合条件的纯文字也可点击 **补充本轮**。
上一条消息在确认送达前会单独保留。未确认送达时，编辑框为空就恢复原稿，已有内容则通过
**切换暂存草稿** 逐份找回。重发前请先核对会话记录，以免重复发送。
如果会话中出现 **发送未确认**，点 **复制原文** 可以取回文字，保留原有空格和换行。复制不含提示或附件，也不会重发。仅有图片时请从草稿中找回附件。
使用输入法时，按住 `Esc` 取消组字不会中断任务。若要中断，请先松开再单独按一次 `Esc`。
归档前需先处理当前会话的草稿。关闭窗口时如有未发送的草稿，会提示确认。草稿不写入磁盘。

### Antigravity CLI 主屏阅读

在本地终端运行 `agy` 开始对话。用 `agy --continue`（或 `agy -c`）继续最近的会话，
用 `agy --resume <ID>` 或 `agy --conversation <ID>` 恢复指定会话。带初始问题启动可用
`agy -i "解释这个项目的测试入口"`。在 Block 或 Chat 的主屏对话中，有历史输出时，
用滚轮或 `PageUp` / `PageDown` 翻阅。
切到备用屏后，翻页由 agy 处理。未登录时，agy 1.6.4 会先显示登录选项。
可以用上下键移动，按两次 `Ctrl+C` 退出。`agy agentview --needs-you` 使用原生会话导航。
`agy -p`、`--print`、`--prompt`、`--hub` 和管理子命令均不启用对话阅读。
用 `JTERM_AGENT_SCROLLBACK=0` 启动终端可关闭主屏阅读适配。

### Claude / Codex CLI 会话滚动

本地终端默认让 Claude 使用 classic renderer。Codex 按自己的 `[tui]` 设置选择渲染模式。

在 Block 和 Chat 中，全屏 Codex 仍决定每格滚轮移动多少行。终端比对滚动前后的文字，确认行高和位移后，只平滑移动对应的正文区域。中英文混排触发行高调整时，会短暂保留上一帧，避免输入栏跟着上下跳。
无法确认连续文字、正在选择文本或系统关闭 GTK 动画时，直接显示原生画面。要单独关闭这项效果，可在终端的 config.toml 顶层设置 `codex_smooth_scroll = false`，然后打开新终端。无需改动 Codex 配置。

在 Codex CLI 0.179.0 的输入框中执行 `/agents` 可打开 Command Center。聚焦文件预览时，按 `Ctrl+X` 再按 `c` 可回到输入框。

本地全屏 Codex 支持 Command Center、对话和文件预览分别滚动。将鼠标移到要阅读的栏上滚动，分隔线和其他栏保持原位。连续滚动和反向滚动会缩短过渡时间，避免画面落后于滚轮。每格滚动的距离仍由 Codex 决定。切换文件、调整窗口或多栏同时变化时，如果无法确认哪个区域在滚动，终端直接显示最新画面。

在本地全屏 Codex CLI 会话中，可以直接操作回复和侧栏里的图片。

- **左键单击** 用系统默认图片查看器打开预览图。
- **`Ctrl` + 左键单击** 复制预览图到剪贴板。已有的链接仍优先按链接处理。
- **`Ctrl+Shift+V` 或 `Shift+Insert`** 粘贴文字或将剪贴板中的截图添加为附件。
- **`Shift+Enter`** 在输入框里换行，继续编辑草稿。

打开或复制的图片保留 Codex 发给终端的像素，分辨率可能低于原文件。
图片粘贴已在 Codex CLI 0.179.0 上验证。使用旧版时可直接按 `Ctrl+V` 让 Codex 读取截图。

通过 SSH 连接后，在远端全屏 Codex CLI 中按 **`Ctrl+V`** 可添加本机截图。看到 `[Image #1]` 后再发送。
终端会复用已有 SSH 连接，或对已信任的主机使用免交互认证，无需转发 X11。
仅上传纯图片剪贴板中的 PNG、JPEG、WebP 或 GIF，单张上限 8 MiB。
图片保存在远端私有目录 `/tmp/jterm-codex-<随机值>/`，供稍后提交时读取，直至用户或系统清理。
此流程已用 Codex CLI 0.180.0 验证。

在支持侧栏的 Codex 全屏会话中，点击回复里的图片链接即可在侧栏预览。
在本地全屏 Codex CLI 0.180.0 中，按 `Ctrl+X` 再按 `t` 打开 **Open in sidebar**。
用方向键选中 **Files** 下的文件，按 `Enter` 只在侧栏预览。单击回复里的文件链接也能预览。
要编辑源码或文本文件，在列表中直接按 `e`，或在预览获得焦点后按 `e`。Vim9 会打开原文件，沿用你的 `~/.vimrc` 和插件。
用 `:wq` 保存退出，或用 `:q` 退出未修改的文件，回到原会话和预览。无法核对原文件路径时不会启动 Vim。
打开预览后，按 `Ctrl+X` 再按 `s` 聚焦侧栏，按 `Ctrl+X` 再按 `z` 可放大或还原预览。
按 `Ctrl+X` 再按 `c` 回到主输入框。
打开多张图片后，用 `←` 和 `→` 切换，按 `Esc` 关闭当前预览。调整窗口大小时，图片会随侧栏重新定位。

本机前台运行 Codex CLI 时，鼠标移到回复中的 `sandbox:/mnt/data/…` 路径上会显示手形指针。单击路径即可在原生侧栏查看图片、报告、表格或 ZIP 文件，无需按 Ctrl。拖选文字不会打开文件。文件必须仍在本机的 `/mnt/data` 目录内，远程会话和符号链接不支持本地预览。

在本地全屏 Codex 中，单击文件链接即可预览。按 `Ctrl+X` 再按 `s` 聚焦侧栏。当底栏同时显示 `c copy path` 和 `p show path` 时，可以使用下表中的快捷键。
按 `Ctrl+X` 再按 `z` 放大预览。在 Codex CLI 0.179.0 中，即使窗口仅有 20–24 列，只要放大后底部两行分别显示 `esc close` 和 `c copy path …`，快捷键仍可用。窗口更窄时请先加宽。没有路径视图的旧版（如 0.172.0-alpha.2）保留原生按键。

**原生侧栏预览**　在 Codex 的文件栏按 `o`、双击标签文件名或单击底部的 **o open with…**。可以查找文字、缩放图片、翻阅 PDF 或切换工作表和 SQLite 表。按 `Alt+PageUp`、`Alt+PageDown` 翻页，按 `Alt+Home`、`Alt+End` 到首末页，也可按 `Ctrl+J` 选中页码，输入数字后按回车跳转。按 `Ctrl+R` 刷新，原页已不存在时回到首页。KRA、KRZ 和 ORA 优先显示合并图。Sketch、ODG、OTG、FCStd 和 3MF 可查看内嵌缩略图。CBZ 按文件名中的数字顺序翻图，末尾保留文件清单。CSV、TSV、TAB、PSV、XLSX、ODS 和 SQLite 每页最多显示 200 条记录。宽表每 16 列一页，后续列组重复首列方便对照，翻完所有列再看下一批记录。工作簿和数据库按连续页码切换到下一张表。长日志、JSONL 和压缩包目录也可翻页。点击 **Open in default app** 或在原生预览中按 `Ctrl+O`，可用系统默认应用打开原文件。预览失败时也能使用此按钮。按 `Esc` 或点关闭按钮返回。[支持的格式、可选依赖和限制](docs/codex-native-preview.md)

侧栏还可以用翻页键切换 OBJ、STL 和 ASCII PLY 的四个视角，或在 GPX、KML 和 GeoJSON 的离线图形与原文之间切换。NPY、NPZ 可查看数组形状、类型和数值样本，ICS、IFB 与 vCard 文件按日程或联系人翻页。

**HTML 网页预览**　在源码侧栏按 `o` 或双击标签上的文件名，在独立的 WebKitGTK 窗口中渲染本地 `.html`、`.htm` 或 `.xhtml`。单击文件链接只看源码，不运行脚本。按 `Ctrl+R` 或 `F5` 刷新。按 `Esc` 依次收起查找栏和预览窗口，`Ctrl+W` 可直接关闭窗口。原会话和源码仍保留。

**页内查找**　按 `Ctrl+F` 或点击放大镜查找渲染后的文字，默认忽略大小写。按 `F3` 或在查找框中按 `Enter` 跳到下一处，加按 `Shift` 返回上一处，首尾循环。查找栏打开时，按 `Ctrl+I`（**Aa**）区分大小写，按 `Ctrl+B`（**Ab…**）限定词首。两项可组合。查找 `alpha` 时，词首模式会命中 `alphabet`，跳过 `xalpha`。

搜索词最长 1,024 个字符。若粘贴后显示 `Max 1024 chars`，请缩短并核对搜索词。每次跳转或刷新都会重新计数，页面脚本增删文字后也能查看最新结果。刷新时会保留查找词和选项，避免跳回第一处。收起查找栏后，按 `F3` 继续查找。切换文档会清除查找词和选项。

**缩放**　`Ctrl++` 或 `Ctrl+=` 放大，`Ctrl+-` 缩小，`Ctrl+0` 恢复 100%。数字小键盘上的加、减和零也可配合 `Ctrl` 使用。也可在标题栏用加减按钮调整 30% 到 300% 的缩放比例，点击百分比复位。刷新会保留缩放比例。

**Live**　网页预览默认自动更新。保存页面或已加载的本地资源后，连续保存会合并为一次刷新。加载期间的更改会等本次加载结束后再刷新。若当前段落有稳定的 HTML `id`，即使上方增删了内容，预览也会尽量把它留在屏幕原处。找不到该段落时恢复滚动偏移，旧版 WebKit 使用内置的位置恢复功能。

编辑器暂时移走页面时，Live 会保留已显示的内容并提示 **Waiting for page to be saved…**。即使在文件缺失时手动刷新，仍可修改查找词和选项。页面恢复后会按最新设置查找。只要同一页面仍请求此前加载过的样式表或脚本，它们稍后恢复时也会自动更新。每页最多监听 128 个文件，包括等待恢复的文件。

刷新会重新运行脚本，可能重置表单。点击 **Live** 或按 `Ctrl+Shift+R` 可暂停或恢复自动更新。用 `Alt+←` 和 `Alt+→` 在本地页面间后退和前进。标题栏显示当前文件，**Open in browser** 始终打开最初的文件。

预览支持 JavaScript，可加载页面同目录及子目录中的常用资源（不跟随符号链接，单个文件上限 64 MiB）。页面依赖 CDN 或上级目录资源时，点 **Open in browser** 或按 `Ctrl+O` 用系统浏览器打开原文件。Linux 原生预览使用 `/usr/bin/python3`，Debian/Ubuntu 上的可选依赖为 `python3-gi`、`gir1.2-gtk-3.0` 和 `gir1.2-webkit2-4.1`。预览组件不可用时，优先使用系统浏览器，最后交给 `xdg-open`。

| 操作 | 效果 |
| --- | --- |
| `h` | 按页查看文件、摘录、工具和导航快捷键。8 秒内再按一次翻页，停顿 8 秒后从第一页开始。 |
| `o` 或双击标签上的文件名 | HTML 打开网页预览。其他文件在原生侧栏预览，可选 **Open in default app**。 |
| `e` | 用 Vim9 编辑源码，包括 HTML、TSX 和 SVG。其他媒体仍用系统应用打开。 |
| 双击可见行号 | 用 Vim9 直接编辑该行。单击保留原本的预览操作。 |
| `f` | 打开文件所在目录。 |
| `y` | 复制 Markdown 引用，带绝对路径和识别到的行号，例如 `[app.rs:42-45](/work/app.rs#L42-L45)`。 |
| `x` | 复制带文件链接、行号和语言标记的 Markdown 代码块。 |
| `r` | 只复制源码，保留缩进并合并屏幕折行。 |
| `a` | 收集当前代码段，显示已收集数量，保持剪贴板不变。 |
| `i` | 核对合集，显示已收集数量或首个失效项的序号。 |
| `l`（小写 L） | 只复制合集中的 Markdown 链接，每行一个，带路径和行号。 |
| `w` | 按收集顺序复制所有链接和代码块。 |
| `0` | 复制合并后的 Markdown，标题仅含文件编号、文件名和行号，省去本机目录。 |
| `1`–`8` | 按收集顺序只复制指定的一段，标题省去本机目录。其他段落失效不影响复制。 |
| `9` | 原地合并同一文件内相邻或重叠的摘录，腾出空位。剪贴板保持不变。 |
| `n` | 在原文件中重新定位行号偏移的摘录，不写入剪贴板。 |
| `g` | 重新核对合集，移除所有内容已变或无法读取的摘录，保留其余摘录的顺序。 |
| `u` / `z` | 移除当前最后一段（不会撤销合并）/ 清空合集。 |
| `v` | 在当前文件打开 `:VimrcActions`，可搜索插件操作。 |
| `t` / `s` | 用 SimpleTree 定位当前文件，或用 SimpleFinderFiles 搜索项目文件。 |
| `b` / `d` | 用 SimpleGit 查看逐行提交记录，或对比当前文件与 HEAD。 |

五个插件快捷键和 `e` 采用相同的文件规则，沿用 `~/.vimrc`。缺少对应命令时仍可直接编辑。Git 视图需要已跟踪的文件。
Vim9 优先定位到高亮首行，临时标出可见的高亮范围。开始插入或切换文件时，标记自动消失。没有高亮时，滚动后定位到首个可见行号。
如果 Codex 标出了具体字符，Vim9 会在核对原文后跳到该列。窄栏隐藏行号时，滚动到首行右侧出现 `↑`。即使首行在文件中重复，`e` 和 `y` 也会用后续可见行核对位置。唯一匹配时直接定位到首行，底部带 `↓` 的未完折行也可用于定位。无法确认时由 Vim 自行恢复，`y` 只复制文件链接。

`x` 和 `r` 优先复制当前可见的高亮代码。没有高亮时，复制从首个可见行号开始的代码。窄栏隐藏行号时，如果高亮内容在文件里重复，会用可见的相邻行核对位置，只复制高亮部分。
既没有行号也没有高亮时，至少显示两个非空屏幕行，且可见内容须在原文中唯一匹配。在文件顶端，匹配须从第一行开始。
滚动后，确认首行右侧有 `↑`，并让首行从一条完整的非空代码行开始，即可用 `x`、`r` 复制或按 `a` 收集。若首行可能是折行的后半段，请加宽预览以显示行号。
复制前会核对本地 UTF-8 原文，文件上限为 1 MiB，选区上限为 256 个屏幕行和 64 KiB 源码。如果最后一行没显示完整、内容已变或路径指向符号链接，剪贴板保持不变。

**跨文件收集**　在实现文件和测试文件的预览中各按一次 `a`。想让 Codex 定位这两处代码时按 `l`，需要附上代码时按 `w`。两种格式都包含本地绝对路径，对外分享前请检查。
`a` 和 `x` 选取同一段代码。同一文件的不同范围可以分别加入，重复加入同一范围只会原位更新。合集最多 8 段，含链接、围栏和分隔符共 64 KiB。

**连续操作**　聚焦文件预览后，可以连按 `a`、`0` 收集并复制。连按 `a`、`z`、`l` 会先收集、再清空，最后因合集为空而保留剪贴板。
读取路径期间，后续的摘录快捷键按输入顺序等待。原预览恢复后才会继续处理。切换终端或前台进程会取消等待中的操作。通过路径视图打开编辑器或系统应用时，也会等原预览重新获得焦点。
同一选区连续按多次 `a` 时，首次成功摘录后会合并队列中紧接着的 `a`。如果中间按了 `z` 或 `u`，后面的 `a` 会重新读取。
搜索框和聊天输入框仍可正常输入这些字符。粘贴整串文字不会触发连按操作。

**快速输入后回车**　Codex CLI 0.179.0 可能把密集键入识别为粘贴，紧接着的回车会留在草稿里。先确认输入已显示、内容完整且尚未提交，再决定是否发送。
使用高速键盘或自动化输入时，可用 `codex -c disable_paste_burst=true` 启动单次会话。此选项会关闭 CLI 对连续字符的粘贴推断，未经括号粘贴协议标记的多行文本可能直接提交。粘贴多行内容时建议保留默认设置。

**减少重复上下文**　在同一文件里先收集第 8–10 行，再收集第 10–12 行。按 `0` 得到第 8–12 行，重叠的第 10 行只出现一次。按 `2` 仍能单独复制第 10–12 行。
`0` 按文件首次出现的顺序分组，组内按行号排列，只合并相邻或重叠的范围。分离的范围保持为独立代码块。不同目录中的同名文件用编号区分。执行 `g` 后保留的摘录按顺序重新编号。
数字键只省去标题中的目录。文件名和代码正文仍可能包含敏感信息，分享前请检查。

**腾出空位**　按 `9` 可将上例中的两段合成一个第 8–12 行的摘录。每组占用最早加入的位置，随后依次重新编号。中间有空档的范围仍分开保留。
任一段失效、合并后单段超过 256 行或合集超过 64 KiB 时，所有摘录保持原样。合并后按 `u` 会移除当前最后一段。想保留原编号时用 `0` 导出即可。

`0`、`l` 和 `w` 每次都会核对全部原文。任一段失效时，剪贴板保持不变。可等待文件恢复后按 `i` 复查，或在预览刷新后按 `a` 更新原范围。
例如在文件开头插入一行后，原来的第 42–45 行移到了第 43–46 行。先按 `n`，再按 `l` 或 `w` 复制。每段失效摘录都必须在原文件中按整行唯一匹配，纯空白段不参与迁移。任一段无法定位或两段指向同一范围时，整组合集保持原样。
只想保留仍有效的摘录时，按 `g` 再复制。`g` 也会移除暂时无法读取的摘录，只影响本终端内存里的合集，不修改文件。
合集按终端和前台 Codex 进程隔离。检查、清理和复制合集都不会切换当前预览。

用 `:q` 退出或 `:wq` 保存退出，回到原来的 Codex 会话。插件打开多个分窗时，保存后可用 `:qa` 一起退出。
Codex CLI 0.179.0 会在保存后自动刷新预览。读取路径会短暂切换到路径视图，只有 `y`、`x`、`r`、`l`、`w` 和 `0`–`8` 会写入剪贴板，不会自动粘贴或发送。

主屏会话可拖动右侧滑轨阅读历史，滚动范围受终端的 scrollback 容量限制。
运行中的 Codex / Claude 会话也支持直接按 `PageUp` / `PageDown` 翻阅，
相邻页保留两行上下文；滚轮和翻页沿同一条逐帧轨迹移动，触控板与拖动滑轨
直接跟随手势。向上阅读时，后续输出不会抢回阅读位置。
这些快捷键只接管主屏中的交互会话；全屏编辑器、CLI 的全屏 transcript
和带修饰键的操作继续交给应用。
新会话、任务终端和恢复的会话采用相同设置，不改写 CLI 配置文件。

使用底部输入栏时，主屏 Codex CLI 的 **活动摘要** 可展开查看最近的命令和输出。
多行草稿显示在 **CLI 输入** 区域，点击可继续在原会话输入。选择 **原始终端** 可查看终端保留的历史。
打开 `/` 命令菜单、`@` 补全或 `Ctrl+R` 历史搜索时，摘要会暂时隐藏，按 `Esc` 关闭菜单后可继续编辑草稿。
审批和编号选项直接在原始终端中处理。

用 `JTERM_AGENT_SCROLLBACK=1` 启动终端可为 Codex 添加 `--no-alt-screen`，
将输出保留在主屏历史中。用户也可以直接传入此参数。
`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=0 claude` 可显式使用 Claude 全屏模式。
用 `JTERM_AGENT_SCROLLBACK=0` 启动终端可关闭主屏 CLI 阅读适配及 Claude 的兼容默认值。

Click the **Agent Workspace** heading in the sidebar to show or hide its conversations, filters, and tasks. The setting is saved as `agent_workspace_enabled` (default `true`); terminal navigation, active sessions, drafts, and background work stay in place.
