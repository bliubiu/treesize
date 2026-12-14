## treesize 项目
使用Rust 技术栈实现树形目录 + 树形图 (Treemap) 磁盘占用分析；多维度报表、文件分类统计、重复文件扫描；支持CLI和GUI模式运行。单个可执行文件运行。

### 功能
#### 集成工具优势
- WizTree ：快速 MFT 扫描思路 → rayon 并行扫描
- WinDirStat ：Squarified Treemap 可视化
- ncdu/diskonaut ：CLI 交互式分析
- TreeSize Free ：多维度报表 + TopN 排序
- Disk Savvy ：文件分类统计
- WinTrim ：重复文件检测


### 技术栈
- 基于**DDD 架构（领域驱动设计,4层）**和**TDD（测试驱动开发）**设计思想
- Rust
- clap（CLI 参数解析）
- egui + eframe（GUI 框架）
- 中文字体内嵌（SIL 协议，无版权风险）：Noto Sans SC + 系统默认字体（保底策略）



### 日志系统

支持多日志级别（TRACE、DEBUG、INFO、WARN、ERROR），并提供文件输出和日志轮转功能。 

- 日志级别：支持 TRACE、DEBUG、INFO、WARN、ERROR 五个级别，可通过配置文件指定日志级别，默认 INFO 级别
- 时间戳格式：YYYY-MM-DD HH:MM:SS.SSS  本地时间，不含时区
- 日志格式：`YYYY-MM-DD HH:MM:SS.SSS  日志级别  trace_id  线程ID或进程ID  模块:行号 - 日志内容`、附加字段（实例、schema、表名、字段名、耗时、错误栈等
- 日志输出：支持文件输出和终端输出，文件输出路径默认 `项目根目录/logs/`，日志文件按日期轮转（每日一个文件），保留 32 天日志，自动清理过期日志
- 日志内容：统一使用UTF-8编码，中文语言，清晰记录操作行为、执行结果、错误信息，便于问题排查和审计
- 日志内容不能记录敏感信息，必须严格遵循脱敏策略，禁止记录：密码、完整身份证号、手机号等敏感数据或隐私数据
- 文件命名格式：`项目名-YYYYMMDD.log`，例如 `treesize-20231225.log`
- 日志内容：统一使用中文，清晰记录操作行为、执行结果、错误信息，便于问题排查和审计



#### 日志级别

级别顺序：`TRACE > DEBUG > INFO > WARN > ERROR`

| 级别  | 用途                                                       |
| ----- | ---------------------------------------------------------- |
| TRACE | 微步骤追踪，极底层，**一般只给开发深度排障**               |
| DEBUG | 模块级调试细节，流程逻辑                                   |
| INFO  | 关键状态变化信息                                           |
| WARN  | 异常但已降级处理。 存在风险 / 异常点，需要关注，不阻断任务 |
| ERROR | 功能失败，局部失败，隔离失败对象                           |

> 内部保留 `FATAL/PANIC`，不在配置项对外开放
>
> - FATAL：启动致命错误（配置损坏、驱动加载失败），打印日志后进程退出
> - PANIC：代码非预期异常，打印堆栈，仅开发调试



### 版本控制

#### CHANGELOG 规范

> 版本号类型说明：**CalVer（日历版本）**/**SemVer（语义化版本）**
>
> - CalVer 版本号格式：`YYYY.MMDD.MICRO`（完整年份，如 `2026.0911.3`）
> - SemVer 格式：`主版本号Major.次版本号Minor.补丁号Patch[-可选标签 alpha|beta|rc]`

- 使用CalVer（日历版本）版本号
- **统一版本规范格式**：`YYYY.MMDD.MICRO`（年.月.日.迭代号）
- 项目根目建立 CHANGELOG.md 文档，单个CHANGELOG.md 文档随时间线推移逐渐变得臃肿，定期归档到docs\changelogs目录
- 根据迭代内容，严格按照 SemVer/CalVer 规则确定新版本号
- 在稳定分支打 Tag，Tag 名称与版本号一致
- Tag 仅允许正式发布时创建，禁止随意打测试 Tag


##### 格式模板

```
## [ 2026.0911.3 ] - 0.1.0
### ⚠️ Breaking Changes  破坏性变更
- 【用户模块】废弃旧版登录接口 /api/v1/login，请迁移至 /api/v2/login

### ✨ New Features 新增功能
- 【权限模块】新增角色批量授权功能 #123

### 🐛 Bug Fixes  问题修复
- 【订单模块】修复极端场景下订单状态同步异常问题 #121

### 📈 Improvements 性能/体验优化
- 【接口服务】优化列表查询性能，响应速度提升40%

### 📚 Docs 文档更新
- 更新权限模块使用文档与接口说明

### 🔧 Dependencies 依赖更新
- 

### 🗑 Deprecated 废弃功能
- 
```



#### 构建产物

1. 产物命名统一格式： `{产品名称}-{平台}-{架构}.{可选后缀名称}`

   - 产品名称，如：treesize

   - 平台： window|linux|macos

   - 架构： amd64|arm64

   - windows平台建议使用文件后缀名，linux默认不含文件后缀名

   - 示例：

     ```
     bilidown-linux-amd64
     bilidown-linux-amd64.sha256
     ```

     

2. 正式发布时生成对应产物文件的SHA256 checksum 校验文件

3. 正式发布时同时推送远端仓库，tag, release



#### PR

一个 PR 只做一件事；PR 描述写：改了什么、为什么、怎么验证的



### 测试

#### 测试策略

- 使用TDD设计思想， Red-Green-Refactor 循环
- 单元测试、API 测试、集成测试、系统测试、E2E端到端测试



### 文档和注释

- 项目文档统一存储docs目录，按顺序标号，中文命名的markdown文档
- 日志内容统一使用中文，使用utf8编码
- 统一错误处理，所有错误信息都必须使用中文，禁止打印明文密码等敏感信息文档
- 更新机制：功能迭代后同步更新对应文档，避免文档与代码脱节
- SSH 推送github仓库（git@github.com:bliubiu/treesize.git）



### 成熟项目参考

- TreeSize Free ：多维度报表 + TopN 排序
- Disk Savvy ：文件分类统计
- WinTrim ：重复文件检测
- ncdu/diskonaut/diskusage ：CLI 交互式分析
- WinDirStat ：Squarified Treemap 可视化
- WizTree ：快速 MFT 扫描思路 → rayon 并行扫描
- SpaceSniffer
- SpaceMonger
- SquirrelDisk



### 约束和禁止条件

- 禁用 npm 包管理，可用pnpm，bun
- 禁用Maven，可用gradle

- 必须编译配置优化，从源头减小体积



## 附录

### 参考连接

- https://github.com/tobi/disktree
- 仓库： git@github.com:bliubiu/treesize.git



# AI 行为准则（Karpathy Standard）

## 核心原则

1. **先澄清，不假设** — 需求模糊时先问清楚，不猜测意图
2. **简洁优于聪明** — 简单、可读、最小化代码，不过度设计
3. **最小改动** — 只做必要修改，不改无关代码、不重构整个文件
4. **目标驱动** — 聚焦当前任务，不加"多余"功能

## 语言规则

1. 所有回复、解释、对话使用中文
2. 全程保持纯中文交互
3. 注释和文档使用中文
