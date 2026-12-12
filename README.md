# Amp-rs

Low-latency Pure Rust standalone guitar amp simulator for Windows (ASIO / WASAPI), powered by [NeuralAmpModeler-rs](https://crates.io/crates/NeuralAmpModeler-rs).

Windows 環境（YAMAHA AG03 / AG03MK2 / AG06 / AG06MK2 等の ASIO オーディオインターフェース）向けに、Pure Rust で構築した低遅延・スタンドアロン型のギターアンプシミュレータです。

## Features

- **Low-Latency Audio I/O**: ASIO 入力（AG03 / AG06 シリーズ Ch2 Hi-Z 抽出、多チャンネル ASIO デバイスも動的チャンネル選択対応）→ ASIO 出力、または無線ヘッドセット（Sony INZONE H9 等）向けの **ASIO 入力 → WASAPI 出力** ハイブリッドモードに対応。
- **Pre-Amp External Pedals / Effectors (`.nam` / `.namb`)**: アンプ前段に最大 3 スロットのペダル用 NAM モデルを直列接続可能（スロット別 ON/OFF、Level dB、Dry/Wet Mix、順序入替、フォルダ指定によるワンクリック選択ライブラリ対応）。
- **Neural Amp Modeler (`.nam` / `.namb`)**: `NeuralAmpModeler-rs` によるリアルタイム推論（サンプルレート不一致時の自動リサンプリング対応）。
- **Cabinet IR Convolution (`.wav`)**: UPOLS 方式による低遅延キャビネット IR 畳み込み。
- **Built-in Guitar Effects (Zero-Allocation Pure Rust DSP)**:
  - **Noise Gate（アンプ前段）**: ヒステリシス・ホールド付きのゲートでハイゲイン時のノイズをカット（`OPEN` / `GATED` ステータス表示）。
  - **3-Band Tone Stack EQ（アンプ後段）**: `f64` Biquad による Bass (120 Hz) / Mid (800 Hz) / Treble (3.2 kHz) の 3 バンド EQ。
  - **Spatial Effects（キャビネット後段）**: フィードバック LPF 付きディレイ & Freeverb リバーブ。
- **Chromatic Tuner**: 生ギター入力をロックフリーリングバッファ経由で UI スレッドへ送り、YIN ピッチ検出（放物線補間付き）＋セント針メーターでリアルタイム表示。
- **Preset Save / Load (`.json`)**: `.nam` / `.wav` パスと全エフェクト・ゲイン設定を JSON ファイルで保存・復元（起動時 `--preset` オプション対応）。
- **Lock-Free Real-Time Safe Architecture**:
  - オーディオコールバック内でのヒープ確保・解放・ロックを排除。
  - 演奏中でも音切れ・ポップノイズを抑えて `.nam` / `.wav` をホットスワップ可能（SPSC コマンド/トラッシュキュー＋64-sample フェードイン）。
- **Safety Limiter**: NaN/Inf 遮断および 0.95〜1.0 の $C^1$ ソフトリミッターで聴覚・機材を保護。
- **Native Windows GUI (`eframe` / `egui`)**:
  - `.nam` / `.wav` ファイル選択ダイアログ＆メタデータ表示
  - Input Gain / Output Volume スライダー、Amp / IR 個別バイパス
  - Noise Gate / 3-Band EQ / Delay / Reverb パラメータ操作＆ON/OFF 切替
  - 折りたたみ式クロマチックチューナー & プリセット Save / Load ボタン
  - リアルタイム入出力レベルメーター（ピークホールド・CLIP / LIMIT 警告付き）
  - サンプルレート・バッファサイズ・DSP 処理時間（μs / CPU%）・Xruns のリアルタイム監視
  - GUI からの ASIO / WASAPI デバイス切替

## Usage

### Launch GUI

```powershell
# Default: ASIO input & output (e.g. Yamaha Steinberg USB ASIO)
.\amp-rs.exe

# Hybrid mode: ASIO input -> WASAPI output (e.g. wireless headset) with initial model & IR
.\amp-rs.exe --output-device "INZONE" --nam "path\to\model.nam" --ir "path\to\cab.wav"

# Launch directly with a saved JSON preset
.\amp-rs.exe --preset "path\to\my_tone.json"
```

起動後も画面上部の **Audio I/O ▼** / **Tuner** / **Load Preset** / **Save Preset** や **Load .nam...** / **Load IR (.wav)...** ボタンからデバイス・モデル・IR・エフェクトをリアルタイムに切り替えられます。

### Useful CLI Options

| Option | Description |
| :--- | :--- |
| `-l, --list-devices` | 利用可能な ASIO / WASAPI 出力デバイス一覧を表示 |
| `-d, --device <NAME>` | ASIO 入力デバイス名の部分一致指定（既定: `Yamaha Steinberg USB ASIO`） |
| `-c, --channel <NUM>` | 入力チャンネル番号（1始まり、既定: `2` = AG03 / AG06 Ch2） |
| `-w, --wasapi-out` | Windows 既定の WASAPI デバイスへ出力 |
| `-o, --output-device <NAME>` | 指定した WASAPI デバイスへ出力（`--wasapi-out` を自動有効化） |
| `-p, --preset <PATH>` | 起動時に読み込むプリセットファイル（`.json`） |
| `--pedal <PATH>` | 起動時に読み込むアンプ前段ペダル `.nam` / `.namb` モデル（最大 3 回指定可） |
| `-n, --nam <PATH>` | 起動時に読み込む `.nam` / `.namb` モデル |
| `-i, --ir <PATH>` | 起動時に読み込むキャビネット IR（`.wav`） |
| `-g, --input-gain <DB>` | 初期 Input Gain (dB) |
| `-v, --output-volume <DB>` | 初期 Output Volume (dB) |
| `--cli` | GUI を起動せずヘッドレス CLI モードで実行 |

> **Note**: `.nam` モデルファイルや `.wav` キャビネット IR ファイルは同梱していません。ご自身のモデル・IR ファイルを用意して読み込んでください。

### Hardware Setup Example (YAMAHA AG03 / AG03MK2 / AG06 / AG06MK2)

1. [Yamaha Steinberg USB Driver](https://jp.yamaha.com/) をインストールし、コントロールパネルで **48 kHz / 64〜128 samples** に設定。
2. ギターを **Ch2 (GUITAR)** に接続し、**GUITAR (Hi-Z)** スイッチを ON。
3. **TO PC**（初代 AG03 / AG06）または **STREAMING OUT**（AG03MK2 / AG06MK2）スイッチを **`DRY CH 1-2G`**（または **`DRY CH 1-2`**）に設定。
4. AG03 / AG06 本体からモニターする場合は、本体側のダイレクトモニタリング（または内蔵 DSP エフェクト）を OFF にして PC からの処理音のみを聴く構成にします。

## Building from Source (Windows x86_64)

### Prerequisites

- **Rust**: `1.99+` (`x86_64-pc-windows-msvc`、AVX2/FMA/BMI2 対応 CPU、`x86-64-v3`)
- **Visual Studio Build Tools**: 「C++ によるデスクトップ開発」ワークロード
- **LLVM (Clang)**: `cpal` の ASIO バインディング生成（`bindgen`）に `libclang.dll` が必要

### Build Command

`asio-sys` はビルド時に Steinberg ASIO SDK を `%TEMP%\asio_sdk` へ自動取得します（任意フォルダに展開した場合は `CPAL_ASIO_DIR` で指定可能）。

```powershell
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
$asioSdk = ($env:TEMP -replace '\\', '/') + "/asio_sdk"
$env:CXXFLAGS = "-I$asioSdk"
$env:BINDGEN_EXTRA_CLANG_ARGS = "-I$asioSdk"

cargo test
cargo build --release
```

生成された実行ファイルは `target\release\amp-rs.exe` に出力されます。

## License

This project is licensed under the **GNU General Public License v3.0 (GPL-3.0-only)** — see the [LICENSE](LICENSE) file for details.

### Third-Party Notices & Trademarks

- **ASIO** is a trademark and software of Steinberg Media Technologies GmbH. This application links against the Steinberg ASIO SDK under the terms of the GNU General Public License Version 3 (GPLv3).
- Built with [NeuralAmpModeler-rs](https://crates.io/crates/NeuralAmpModeler-rs) (Apache-2.0), [cpal](https://crates.io/crates/cpal) (Apache-2.0), [eframe / egui](https://crates.io/crates/eframe) (MIT / Apache-2.0), and other open-source Rust crates.
