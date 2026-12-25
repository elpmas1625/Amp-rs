<div align="center">

<img src="resources/icon.png" alt="Amp-rs Icon" width="96" />

# Amp-rs

**Low-latency Pure Rust standalone guitar amp simulator for Windows (ASIO / WASAPI)**  
Powered by [NeuralAmpModeler-rs](https://crates.io/crates/NeuralAmpModeler-rs)

[![Latest Release](https://img.shields.io/github/v/release/elpmas1625/Amp-rs?include_prereleases&style=flat-square&logo=github&label=Release)](https://github.com/elpmas1625/Amp-rs/releases)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x86__64-0078D6?style=flat-square&logo=windows&logoColor=white)](#quick-start)
[![Audio I/O](https://img.shields.io/badge/Audio-ASIO%20%2F%20WASAPI-E89A3C?style=flat-square)](#features)
[![Rust](https://img.shields.io/badge/Rust-2024%20Edition-DEA584?style=flat-square&logo=rust&logoColor=white)](#building-from-source-windows-x86_64)
[![License: GPL v3](https://img.shields.io/badge/License-GPL--3.0--only-blue?style=flat-square)](LICENSE)

[📖 クイックスタートガイド（AG03 / AG06 向け）](docs/quickstart.md) ・ [✨ 主な機能](#features) ・ [🚀 使い方](#quick-start) ・ [🛠️ ソースからビルド](#building-from-source-windows-x86_64)

</div>

---

Windows 環境（**YAMAHA AG03 / AG03MK2 / AG06 / AG06MK2** 等の ASIO オーディオインターフェース）向けに、Pure Rust で構築した低遅延・スタンドアロン型のギターアンプシミュレータです。  
オーディオコールバック内でのヒープ確保・ロックを排除したリアルタイム安全設計により、演奏中でも音切れを抑えて `.nam` アンプモデルや `.wav` キャビネット IR をホットスワップできます。

<div align="center">
  <img src="docs/images/gui-main.png" alt="Amp-rs Main Studio GUI" width="820" />
  <br />
  <sub>Essential Core UI — アンプ・キャビネット・ゲイン／レベルメーター・Audio I/O 設定を 1 画面に集約</sub>
</div>

> **Note**: `.nam` モデルファイルや `.wav` キャビネット IR ファイルは同梱していません。ご自身のモデル・IR ファイルを用意して読み込んでください。

---

## Quick Start

> [!TIP]
> **初めて使う方へ**: YAMAHA AG03 / AG03MK2 / AG06 / AG06MK2 の物理スイッチ設定（Hi-Z・`DRY CH 1-2G`・ダイレクトモニタリング回避）から音出し確認・トラブルシューティングまでをまとめた **[📖 AG03 / AG06 クイックスタートガイド](docs/quickstart.md)** をご用意しています。

1. **ダウンロード**: [GitHub Releases](https://github.com/elpmas1625/Amp-rs/releases) から単体実行ファイル（`amp-rs-vX.Y.Z-windows-x86_64.exe`）をダウンロードします（**ZIP 解凍不要**。従来のポータブル版 ZIP も併設しています）。
2. **ドライバー＆本機設定**: Yamaha Steinberg USB Driver（48 kHz / 64〜128 samples 目安）を導入し、AG03 / AG06 の Ch2 (GUITAR / Hi-Z ON) と `DRY CH 1-2G` を設定します。
3. **起動＆デバイス選択**: ダウンロードした `.exe` をダブルクリックして起動し、右上の **Audio I/O** から `Yamaha Steinberg USB ASIO` と `Ch 2` を確認します（無線ヘッドセット利用時は `WASAPI` 出力を選択）。
   - ※ コード署名のないオープンソース配布物のため、初回起動時に Windows SmartScreen（「Windows によって PC が保護されました」）が表示された場合は、**「詳細情報」→「実行」** を選択してください（リリース添付の `SHA256SUMS.txt` でハッシュ検証が可能です）。
4. **モデル読み込み＆演奏**: **Load .nam...** と **Load IR (.wav)...** から手元のファイルを読み込めばすぐに演奏できます。設定は終了時に `%APPDATA%\Amp-rs\config.json` へ自動保存され、次回起動時に自動復元されます。

---

## Features

| カテゴリ | 内容 |
| :--- | :--- |
| **⚡ Low-Latency Audio I/O** | **ASIO 入力 → ASIO 出力**（AG03 / AG06 Ch2 Hi-Z 抽出、多チャンネル ASIO も動的選択対応）および無線ヘッドセット（Sony INZONE H9 等）向けの **ASIO 入力 → WASAPI 出力** ハイブリッドモードに対応 |
| **🔥 Neural Amp Modeler** | `NeuralAmpModeler-rs` による `.nam` / `.namb` リアルタイム推論（サンプルレート不一致時の自動リサンプリング対応） |
| **🔊 Cabinet IR Convolution** | UPOLS 方式による低遅延モノラル `.wav` キャビネット IR 畳み込み（個別バイパス対応） |
| **🎛️ Pre-Amp Pedals (×3)** | アンプ前段に最大 3 スロットのペダル用 `.nam` / `.namb` を直列接続（ON/OFF、Level dB、Dry/Wet Mix、順序入替、フォルダ指定ワンクリックライブラリ） |
| **🎚️ Built-in DSP Effects** | **Noise Gate**（アンプ前段・ヒステリシス/ホールド付）、**3-Band Tone Stack EQ**（`f64` Biquad: 120 Hz / 800 Hz / 3.2 kHz）、**Delay**（フィードバック LPF 付）＆ **Freeverb Reverb**（キャビネット後段） |
| **🎵 Chromatic Tuner & Presets** | YIN ピッチ検出＋セント針メーターのクロマチックチューナー（弾いた単音・コード名と押弦位置を指板上に示す **Fretboard** 表示に切替可能）、`.json` プリセット保存/読込、終了時オートセーブ＆起動時自動復元 |
| **📺 YouTube Practice Player** | Windows WebView2 上の **公式 YouTube IFrame Player API** を別ウィンドウで可視表示。URL / 動画 ID 読込、再生速度変更（`0.5x`〜`1.5x`）、A-B 区間リピート、履歴・ブックマーク保存に対応（音声キャプチャ・ダウンロード非実施） |
| **🎼 Tab Player** | alphaTex 形式のタブ譜（`.atex`）を別ウィンドウで表示・再生（オフライン動作）。再生速度変更（25〜150%）、メトロノーム、カウントイン、ループ、トラック切替 / ソロ、いま押さえる位置と次の位置のダイアグラム表示に対応。Tuner の **Fretboard** 表示と連動し、弾いた音が合うと緑色に点灯 |
| **🎙️ Guitar Recorder & Metronome** | ギター DSP 出力のみを SPSC リングバッファ経由で `.wav` 録音（YouTube 音声・メトロノーム・再生トラック音は非混入）。サンプルカウンタ駆動のジッターレスメトロノーム（BPM・拍子・カウントイン・録音時 BPM の再生自動同期）、重ね弾きモニター、YouTube 同期スタート＆オフセット調整に対応 |
| **🛡️ Lock-Free & Safety** | オーディオコールバック内のヒープ確保・ロックを排除。SPSC ホットスワップ（64-sample フェードイン）＋ NaN/Inf 遮断 & $C^1$ ソフトリミッターで聴覚と機材を保護 |
| **🖥️ Native Windows Studio UI** | ダークスタジオテーマのネイティブ GUI（リリース版はコンソール非表示）。普段使うコア操作を常時表示し、オプション FX は折りたたみラックに集約 |

<details>
<summary>📸 Optional FX &amp; Tools ラック展開時のスクリーンショットを見る</summary>
<br />
<div align="center">
  <img src="docs/images/gui-fx-rack.png" alt="Amp-rs Optional FX & Tools Rack" width="820" />
  <br />
  <sub>シグナルチェーン LED・ロータリーノブ・Noise Gate / 3-Band EQ / Delay &amp; Reverb / Pedals / Tuner をタブ切替で操作</sub>
</div>
</details>

---

## CLI Usage & Options

通常は `amp-rs.exe` のダブルクリックで GUI 起動できますが、コマンドライン引数で初期モデル・プリセット指定やヘッドレス CLI 実行も可能です。

<details>
<summary>💻 CLI 起動例とオプション一覧を展開する</summary>

### 起動例

```powershell
# Default: ASIO input & output (e.g. Yamaha Steinberg USB ASIO)
.\amp-rs.exe

# Hybrid mode: ASIO input -> WASAPI output (e.g. wireless headset) with initial model & IR
.\amp-rs.exe --output-device "INZONE" --nam "path\to\model.nam" --ir "path\to\cab.wav"

# Launch directly with a saved JSON preset
.\amp-rs.exe --preset "path\to\my_tone.json"
```

### オプション一覧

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
| `--bypass-amp` | NAM アンプモデルをバイパスして起動 |
| `--bypass-ir` | キャビネット IR をバイパスして起動 |
| `--ir-partition <N>` | UPOLS IR パーティションサイズ（samples） |
| `--ir-normalize` | 読み込んだ IR をピーク 1.0 へ正規化 |
| `--license` | GPL-3.0-only ライセンス本文およびサードパーティ表記を表示して終了 |
| `-V, --version` | バージョン情報を表示して終了 |
| `--cli` | GUI を起動せずヘッドレス CLI モードで実行 |

</details>

---

## Building from Source (Windows x86_64)

<details>
<summary>🛠️ ビルド要件・手順を展開する</summary>

### Prerequisites

- **Rust**: `1.99+`（`x86_64-pc-windows-msvc`、AVX2/FMA/BMI2 対応 CPU、`x86-64-v3`）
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

</details>

---

## License

This project is licensed under the **GNU General Public License v3.0 (GPL-3.0-only)** — see the [LICENSE](LICENSE) file for details.

- 単体 `.exe` 配布版にも GPL-3.0-only ライセンス本文およびサードパーティ表記を同梱しており、アプリ右上の **About** ボタンまたは `--license` オプションからいつでも閲覧できます。
- 対応するソースコードは本リポジトリ（[GitHub Releases / Tags](https://github.com/elpmas1625/Amp-rs/releases)）から入手可能です。

### Third-Party Notices & Trademarks

- **ASIO** is a trademark and software of Steinberg Media Technologies GmbH. This application links against the Steinberg ASIO SDK under the terms of the GNU General Public License Version 3 (GPLv3).
- Built with [NeuralAmpModeler-rs](https://crates.io/crates/NeuralAmpModeler-rs) (Apache-2.0), [cpal](https://crates.io/crates/cpal) (Apache-2.0), [eframe / egui](https://crates.io/crates/eframe) (MIT / Apache-2.0), [wry / tao](https://crates.io/crates/wry) (MIT / Apache-2.0), [alphaTab](https://github.com/CoderLine/alphaTab) (MPL-2.0, bundled with the Bravura font under SIL OFL 1.1 and the Sonivox soundfont under Apache-2.0), and other open-source Rust crates.
