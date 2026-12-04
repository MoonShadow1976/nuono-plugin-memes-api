# nuono-plugin-memes-api

Nuono 表情包制作插件，对接 meme-generator 的 HTTP API，支持 Python 版与 Rust 版。表情数量、关键词、参数和素材全部由服务端提供，插件本身不内置表情资源。

## 安装与启动

### 自动安装（默认）

自动安装只用于 **Rust 版**。当 api_url 指向本机、Python/Rust 服务均不可达、api_type 不是 py 且 auto_install 开启时，插件会自动：

1. 查询 GitHub 最新正式 Release，并下载对应平台的 meme-generator 二进制；API 不可用时回退 v0.2.3；
2. 校验 SHA-256 后解压运行文件和资源文件到插件数据目录（..\data\nuono-plugin-memes-api目录下）；
3. 首次运行执行 meme download，下载表情资源（视网络需要数分钟）；
4. 以子进程启动 meme-generator，并等待 /meme/version 就绪；
5. 插件禁用或卸载时停止该子进程。

支持 Windows x86_64、Linux x86_64/aarch64、macOS x86_64/aarch64。Python 版需自行部署，插件只负责调用。自动安装会下载并执行第三方程序；不信任该来源时请关闭 auto_install，改为手动部署。

### 手动或远程部署

已有 Python 或 Rust 版 meme-generator 服务时，把 api_url 改成服务地址并关闭 auto_install。默认地址为：

    http://127.0.0.1:2233

服务部署方式见对应项目仓库。插件不要求服务与 Nuono 在同一台机器。

## 配置

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| api_url | http://127.0.0.1:2233 | meme-generator 服务地址 |
| api_type | auto | auto=优先探测 Rust，失败再探测 Python；py=Python 版；rs=Rust 版 |
| timeout_secs | 60 | 单次 API 请求超时，5-180 秒 |
| auto_install | true | 本机服务不可达时自动下载并启动 Rust 版（Python 版请手动部署） |
| auto_avatar | true | 图片不足时用发送者头像补位 |
| command_prefix | 空 | 制作表情的前缀；留空直接发关键词，设置“表情”后可发 表情爱丽丝说 |
| allow_message_images | true | 是否读取用户消息体里的图片 |
| allow_reply_images | true | 是否读取引用/回复消息里的图片 |
| blocked_words | 傻逼 | 输入文字黑名单，逗号/空格分隔；命中后拒绝绘制 |
| enable_text_memes | true | 是否启用纯文字表情 |
| enable_image_memes | true | 是否启用纯图片表情 |
| enable_mixed_memes | true | 是否启用图文混合表情 |

## 指令

### 表情制作

| 指令 | 说明 |
| --- | --- |
| 表情列表 | 绘制全部表情总览图（可用/禁用全部显示） |
| 表情帮助 / 表情用法 | 绘制完整指令帮助图 |
| [前缀]<关键词/快捷指令> [选项] [文字] | 制作表情；前缀默认空，可设置“表情” |
| 表情详情 <关键词> | 参数、标签，并附 `Lucielle.png` 生成的示意图 |
| 表情搜索 <关键词> | 服务端搜索 |
| 随机表情 [文字] | 按当前参数随机选择 |
| 表情更新 | 刷新缓存并显示服务版本 |
| 标签列表 | 绘制标签总览图，按可用数量排序，可用/禁用分段 |
| 禁用标签 <标签1,标签2> | 按标签禁用表情，多个标签用逗号或空格分隔（bot_admin） |
| 启用标签 <标签1,标签2> | 恢复被标签禁用的表情（bot_admin） |
| 禁用表情 <名称1,名称2> | 单独禁用一个或多个表情（bot_admin） |
| 启用表情 <名称1,名称2> | 恢复被单独禁用的表情，或放行被标签禁用的表情（bot_admin） |

多段文字用 | 或 ｜ 分隔。模板有默认文字时可以直接发送关键词。关键词/快捷指令与文字之间不强制空格，例如 测试你好 也能命中 测试。command_prefix 只影响制作表情，不影响列表、详情、搜索、禁用管理和图片操作。

    表情列表
    摸 你好
    鲁迅说 我大抵是没钱了
    测试 第一段|第二段
    anan_say --expression happy 你好
    爱丽丝说 你好
    低情商 我饿了 高情商 我也饿了
    表情详情 摸
    随机表情 绷不住了

设置 command_prefix 为“表情”后：

    表情爱丽丝说 你好
    表情 anan_say --expression happy 你好
    表情详情 摸

### 帮助与总览图

- `表情列表` 会生成一张 1200px 宽的总览图，包含全部表情，不截断；分为“可用”和“禁用”两段。
- `表情帮助`、`插件帮助`、`表情用法` 会生成帮助图，列出所有指令、选项、禁用管理和图片工具。
- `表情详情` 读取插件素材目录的 `Lucielle.png`；首次挂载会把编译内置副本安装到该目录，已有同名文件则不覆盖。读取失败或图片无效时使用编译内置副本，最后回退 8×8 空白图。结果是图文同条消息，图片位于“用法”上方。
- 图片使用内置 Noto Sans CJK 字体，Windows/Linux/macOS 都能正常显示中文。
- 总览图会随表情数量增高，数量很多时图片会较长；这是为了完整显示所有条目。

### 选项与快捷指令

- 选项来自模板的 params.options，例如 `--expression happy`、`-e happy`、`--circle`、`--circle=false`。
- 选项前缀 `-`/`--` 可以省略：`对称 上`、`对称 top` 与 `对称 -上`、`对称 --top` 等价；带值选项写成 `对称 direction top` 或 `对称 direction=top`。所有模板选项和 `parser_flags` 里的别名都支持省略前缀。
- 选项可以放在文字前或后；`--` 之后的词全部按文字处理，例如 `测试 -- 上` 会发送文字“上”。
- 未知长选项、非法枚举值或越界数字会直接提示，不会把错误参数发给服务端。
- 快捷指令（shortcut）是模板预置的别名/正则，例如 爱丽丝说、一直一直、低情商xx高情商xx；直接发送即可。Python 版 shortcut 的 args 也会作为预置参数应用。
- Python 版的 options 从 params_type.args_type.parser_options 归一化；Rust 版从 params.options 读取。
- 快捷指令可以继续附带文字或选项，显式选项会覆盖快捷指令里的预设值。
- 随机表情会按候选模板分别解析选项；快捷指令请直接使用对应关键词。

### 输入文字黑名单

- `blocked_words` 默认包含“傻逼”，可在控制台修改；多个词用逗号或空格分隔。
- 制作或随机表情时，用户输入命中任一黑名单词会收到警告并拒绝绘制，不会请求后端。
- 检查范围是用户输入的表情参数文字，不检查模板自带默认文字。

### 标签与单个表情禁用

- 标签由后端 info 的 tags 提供；`标签列表` 绘制标签总览图，按可用数量排序，可用/禁用分段。
- `禁用标签 文字, 图片` 会隐藏所有带这些标签的表情，制作、列表、搜索、随机和详情都会拦截；多个标签可用中文逗号、英文逗号、顿号或空格分隔。
- `禁用表情 测试, 要图` / `启用表情 测试 要图` 单独禁用或恢复一个或多个表情，同样支持逗号/空格分隔；整个参数能匹配单个名称时优先按单个名称处理，方便带空格的快捷指令。
- **优先级**：`启用表情` 会单独放行被标签禁用的表情，例如标签“米哈游”被禁用后发送 `启用表情 哈哈`，“哈哈”仍可制作；再次发送 `禁用标签 米哈游` 会取消这次单独放行，把“哈哈”重新禁用。
- 状态保存在插件数据目录的 `disabled_tags.json`（新增 `enabled_keys` 字段），旧文件可直接读取，重启后保留。
- 标签/单个表情管理需要 bot_admin 权限，请在宿主权限设置中给对应账号授权。

### 插件公开统计

发送 `nuono状态` 时，状态卡的“插件公开统计”会显示本插件提供的聚合指标：

| 指标 | 说明 |
| --- | --- |
| 可用表情 | 当前未被标签/单个表情禁用、且未被表情类型开关过滤的表情数量；使用已缓存的表情列表，未缓存时暂不显示 |
| 今日使用 | 今日成功制作表情的次数（按 UTC+08 划分自然日） |
| 昨日使用 | 昨日成功制作表情的次数 |

统计只保存在进程内，不新建数据库；宿主重启后清零。指标不包含账号、群组或用户信息。图片操作、列表、搜索和禁用管理不计入“使用”。

### 取图规则

- 取图优先级：引用/回复图片 > 当前消息图片 > @/自己头像 > 自动头像补位。
- 当前消息里的图片会直接使用。
- 引用消息优先使用 Nuono 统一消息体的 `reply` 快照（QQ 官方等平台会直接带图）。
- OneBot v11 的 reply 段通常只有消息 ID，没有图片快照；快照为空时插件会通过宿主的 `Bot::get_message`（OneBot `get_msg`）反查被引用消息并提取图片。因此引用机器人自己发过的图片，也能继续做对称、翻转等图片操作。
- @机器人自己不会被当作额外的图片头像；引用机器人消息时平台自动补的 @ 也不会参与取图。
- 文本参数“自己”会替换为发送者头像。
- 文字不足时，会把 @ 的用户或“自己”的名称作为文字兜底，再使用模板默认文字。
- 图片数量不足且 auto_avatar 开启时，自动用发送者头像补位。
- 补位后仍不足时提示实际需要多少张图片。
- 单张图片读取失败（例如源图 404）只记录警告并跳过，继续读取后续图片；读取阶段不会先按模板上限截断，所以引用图 404 时后面的当前消息图片仍会被尝试。全部失败才进入头像补位或缺图提示，不会因为一张图 404 直接中断整条指令。
- 图片或文字超过模板上限时只取前几张/前几段。

### 图片操作与 GIF

发送 图片操作 查看全部命令。图片操作只支持 Rust 版后端；Python 版会提示切换后端。当前支持：

| 指令 | 说明 |
| --- | --- |
| 水平翻转 / 左翻 / 右翻 | 水平翻转 |
| 竖直翻转 / 上翻 / 下翻 | 竖直翻转 |
| 旋转 [角度] | 旋转，省略角度使用服务端默认值 |
| 缩放 100x100 / 100x / 50% | 按尺寸或百分比缩放 |
| 裁剪 100x100 / 2:1 / 0,0,100,100 | 居中裁剪或指定边界 |
| 灰度图 / 黑白 | 灰度 |
| 反相 / 反色 | 反相颜色 |
| 横向拼接 / 纵向拼接 | 至少两张图 |
| gif分解 | 拆分 GIF，最多发送前 10 帧 |
| gif合成 [帧间隔] | 多张图合成 GIF |
| gif倒放 / 倒放 | 倒放 GIF |
| gif变速 0.5x / 50% / 20fps / 0.05s | 调整 GIF 帧间隔 |

图片和指令放在同一条消息里发送，回复图片同样可作为输入。

## 说明与限制

- 读取回复图片时先看统一消息体 `reply` 快照；快照没有图片时再反查被引用消息。平台不支持反查时回退到当前消息图片和头像补位，反查请求本身出错会直接提示。
- @ 用户只读取头像，不读取对方发送的图片；机器人自己的 @ 会被忽略。
- GIF 分解最多发送前 10 帧，完整结果未打包成 zip。
- Python 版只支持生成，不支持图片操作/GIF 编辑；Rust 版才提供 `/tools/image_operations`。
- `auto` 会优先选择 Rust 版，这样图片操作可用；如果只有 Python 版，会自动回退到 Python。
- `allow_message_images` / `allow_reply_images` 只控制制作和随机表情的取图；图片操作命令仍然读取用户明确发送/引用的图片。
- `enable_text_memes` / `enable_image_memes` / `enable_mixed_memes` 控制三类模板是否出现在制作、列表、搜索、随机、详情中。
- QQ 官方图片下载失败时会尝试直接用 HTTP 下载一次；仍失败才提示读取失败。
- 自动安装跟随最新正式 Release；GitHub API 不可用时回退 v0.2.3，可通过删除数据目录中的版本标记重新安装。
- 缓存保存在内存中，重启宿主后重新拉取；修改配置会清空后端和表情缓存。
- 标签禁用状态持久化在插件数据目录。
- QQ 官方私聊图片回复使用字符串 openid 目标，避免 `/v2/users/0/files`。
- 回复直接发送，不引用用户触发消息。OneBot 等平台的命令回复（制作结果、列表、标签、管理、图片操作）通过 `send_routed` 主动发送，不设置 `reply_current`，因此不会生成可见的引用段。
- QQ 官方的 `reply_current` 表示被动回复（响应本次指令、消耗被动配额），不会显示为引用气泡；插件只为 QQ 官方设置它，`msg_id`、`event_id` 仍由宿主补齐，不手写平台字段。
- 引用一条消息、带图片或 @ 别人再发送指令（例如 `表情详情 跳`、`[图片]对称`、`[回复]@1550187139 对称`）时，宿主在命令匹配前会忽略句首所有 `[...]` 包裹的占位（`[回复]`、`[CQ:reply,...]`、`[图片]`、`[语音]` 等）以及消息段里真实 @ 到的用户（无论是否机器人）；插件侧也会对直接关键词做同样的兜底剥离。手打的 `@ID` 纯文本不会被误剥离。

## 测试

在 Nuono 仓库根目录执行：

    cargo plugin doctor plugins/nuono-plugin-memes-api
    cargo plugin check plugins/nuono-plugin-memes-api
    cargo plugin test plugins/nuono-plugin-memes-api

默认测试使用本地 mock 服务，不访问外网。需要真实服务时：

    cargo test --manifest-path plugins/nuono-plugin-memes-api/Cargo.toml live_service_lists_and_generates -- --ignored

自动安装启动流程可以用已下载的二进制验证：

    $env:MEME_GENERATOR_BINARY="path/to/meme.exe"
    cargo test --manifest-path plugins/nuono-plugin-memes-api/Cargo.toml live_auto_install_starts_and_stops_binary -- --ignored

## 安全

插件与宿主同进程、同权限运行。自动安装会下载并执行 GitHub Release 中的第三方二进制；只在你信任该来源和网络环境时开启。

## 许可证

GPL-3.0-only，完整文本见 LICENSE。插件与 Nuono 宿主静态链接；meme-generator 作为独立服务运行，其自身许可证不受本插件影响。内置 Noto Sans CJK 字体按 SIL Open Font License 1.1 使用，许可证见 `assets/fonts/LICENSE-NotoSansCJK.txt`。

## 致谢

- [MemeCrafters/meme-generator-rs](https://github.com/MemeCrafters/meme-generator-rs)：表情生成器与 HTTP API。
- [MemeCrafters/nonebot-plugin-memes-api](https://github.com/MemeCrafters/nonebot-plugin-memes-api)：接口调用和图片/文字参数处理参考。
- [Nuono](https://github.com/xinxiuzhu/nuono)：插件 SDK、命令和生命周期模型。
