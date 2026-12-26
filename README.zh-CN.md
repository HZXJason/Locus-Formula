# Locus Formula

[English](README.md) · [公式语言](docs/language.md) · [函数表](docs/functions.md) · [Python](python/README.md) · [Rust](docs/rust.md) · [CLI](docs/cli.md) · [浏览器](docs/wasm.md)

**写一次指标，验证历史回放与实时更新的表现。**

Rust、Python 原生扩展、命令行和浏览器 WebAssembly 共享计算逻辑。你提供 OHLCV、交易时钟和绘图界面。引擎可在本地运行，无需账号或桌面软件。

**[0.1.0-alpha.3](https://github.com/HZXJason/Locus-Formula/releases/tag/v0.1.0-alpha.3)** · [下载离线体验](https://github.com/HZXJason/Locus-Formula/releases/download/v0.1.0-alpha.3/Locus-Formula-Playground.zip) · [Python 安装包](https://github.com/HZXJason/Locus-Formula/releases/download/v0.1.0-alpha.3/Locus-Formula-Python.zip) · [MPL-2.0](LICENSE)

请使用自有或已获授权的脚本及数据。

**alpha.3 更新** · 编译上限提高到 131,072 条操作，支持为末根 K 线[单独设置循环预算](docs/language.md#last-bar-loops)。如果过去用 `7d` 表示自然周，请改用 `1w`。详见[周期边界示例](docs/time-series.md#period-boundaries)和[更新记录](CHANGELOG.md)。

## 快速体验

下载并解压离线体验包，打开 `index.html`，切换中文。预览、更新同一根 K 线，观察已确认数量仍为 96。收盘后变为 97。点击验证，比较实际收盘与重算结果，并查看或复制 JSON 证据。源码包按[构建步骤](docs/wasm.md)生成离线文件。

在仓库根目录使用 Rust 1.100 或更高版本。首次编译可能需要下载依赖。

```sh
git clone --branch v0.1.0-alpha.3 --depth 1 https://github.com/HZXJason/Locus-Formula.git
cd Locus-Formula
cargo run --locked --features cli -- verify examples/formulas/crossover.locus
cargo run --locked --features cli -- run examples/basic.locus --input examples/bars.csv
cargo run --locked --example multi_timeframe
```

第一个命令对合成行情做逐根与批量对照，第二个返回三期均线和高低价差。均线前两个值为空，接着为 12 和 13。第三个展示五分钟结果如何在第五根一分钟柱收盘后生效。

运行 `python3 scripts/agent_demo.py` 可以复现一次真实的信号差异。第六根分钟线收盘时，四期均价 14.25 高于上一根已确认的五分钟收盘价 14，低于正在形成的价格 18。历史结果相同的两份脚本，盘中判断会相反。示例按收盘信号应能回放的需求修正公式。见[可复现验证](docs/verification.md)和[诊断协议](docs/cli.md)。

需要让 Rust、Python 与命令行共用自定义公式和实时验证时，可以采用本项目。只用标准技术指标可以评估 [TA-Lib](https://github.com/TA-Lib/ta-lib)。需要在 JavaScript 生态运行 Pine 可以了解 [PineTS](https://github.com/LuxAlgo/PineTS)，想在 Python 中使用 Pine 风格的指标或策略可了解 [PyneCore](https://github.com/PyneSys/pynecore)。

## Python 原生扩展

```sh
python3 -m venv .venv
.venv/bin/python -m pip install '.[pandas]'
.venv/bin/python -I examples/python_chart.py
```

基础列表和字典输入只需安装 `.`。有对应平台的本地 wheel 时可直接安装文件。输入时间默认是 UTC 毫秒，带时区索引会按绝对时间转换，无法无损转换到毫秒的时间会报错。

```python
from locus_formula import FormulaEngine

engine = FormulaEngine("A: MA(C,2); Spread: H-L;")
engine.history([(1735689600000, 10, 11, 9, 10, 100)])
bar = (1735689660000, 10, 13, 10, 12, 120)
assert engine.update(bar)["values"] == [11.0, 3.0]
assert engine.close(bar)["values"] == [11.0, 3.0]
assert engine.close(bar) is None
```

## Rust 与数据时序

外部项目可在 Cargo.toml 的依赖区添加 `locus-formula = { path = "../Locus-Formula" }`。使用 `Program::compile` 一次编译，再通过 `program.engine()` 创建互不影响的实例。[完整 Rust 示例](README.md#rust) 和[接入指南](docs/rust.md)给出调用方法。

- 历史输入严格递增。盘中每次传入完整的当前柱。更晚的时间戳会隐式确认前一根未收盘柱。更早的历史修正应重新回放。
- [跨周期和跨品种](docs/time-series.md)需要宿主提供时段、确认和可见时间。使用发展中的高周期数据时，刷新后的历史曲线可以与盘中不同。
- [Pine 支持矩阵](docs/pine.md)覆盖部分 v5/v6 指标。库由宿主按精确版本提供。没有交易执行、第三方指标包或完整兼容承诺。
- [AI 校验指南](docs/agents.md)和 [Hub 接口](docs/hub.md)提供结构化诊断。样本通过不能证明任意输入永不重绘。执行陌生公式请参阅[隔离与资源边界](SECURITY.md)。

[性能复测](docs/benchmarks.md) · [中文贡献指南](CONTRIBUTING.zh-CN.md) · [项目声明](NOTICE) · [依赖](DEPENDENCIES.md)

[Locus Desktop](https://github.com/HZXJason/Locus) 是可选的免费闭源桌面软件，提供图表、回放与本地行情研究。公式引擎可独立使用。分享脚本时请附上周期、参数、数据约定和可复现的预期结果。可在 [Locus Hub](https://github.com/HZXJason/Locus-Hub) 查看社区指标及测试。CLI 只在本地核验。

Locus Formula 采用 [Mozilla 公共许可证 2.0](LICENSE)。第三方组件保留[各自的许可](THIRD_PARTY_NOTICES.txt)。
