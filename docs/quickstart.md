# クイックスタートガイド（YAMAHA AG03 / AG06 シリーズ向け）

[← README に戻る](../README.md)

このガイドでは、**YAMAHA AG03 / AG03MK2 / AG06 / AG06MK2** を使って、**Amp-rs** でギターの音を鳴らすまでの手順をステップバイステップで解説します。

> **はじめに（ご用意いただくもの）**
> - Windows PC（x86_64）と Amp-rs（`amp-rs.exe`）
> - YAMAHA AG03 / AG03MK2 / AG06 / AG06MK2 本体と USB ケーブル
> - エレキギター ＋ シールドケーブル
> - ヘッドホンまたはモニタースピーカー（または Windows 接続の無線ヘッドセット）
> - **ご自身の `.nam` / `.namb` アンプモデルファイル** および **`.wav` キャビネット IR ファイル**
>   （※ 本リポジトリおよび配布パッケージには `.nam` / `.wav` ファイルは同梱していません。ユーザーご自身で用意したファイルを読み込んで使用します。）

---

## 全体の信号フロー

```mermaid
flowchart LR
    Guitar["🎸 ギター"] -->|"Ch2 (GUITAR / Hi-Z ON)"| AG["🎛️ AG03 / AG06\nDRY CH 1-2G"]
    AG -->|"ASIO 入力 (Ch2)"| AmpRS["⚡ Amp-rs\nPedals → Gate → NAM → EQ → Cab IR → Delay/Reverb"]
    AmpRS -->|"ASIO 出力 (推奨・最小遅延)"| AGOut["🎧 AG03 / AG06\nヘッドホン / モニター"]
    AmpRS -.->|"WASAPI 出力 (ハイブリッド)"| Wireless["🎧 無線ヘッドセット等\n(Windows オーディオ)"]
```

---

## Step 1. Yamaha Steinberg USB Driver の導入と設定

Amp-rs は低遅延オーディオ入出力に **ASIO** を使用します。まず公式ドライバーをインストールしてください。

1. [ヤマハ公式サイト（サポート・ダウンロード）](https://jp.yamaha.com/support/updates/) から、お使いの機種（AG03 / AG03MK2 / AG06 / AG06MK2）に対応する **Yamaha Steinberg USB Driver** をダウンロードしてインストールします。
2. AG03 / AG06 本体を PC に USB 接続し、Windows のスタートメニューまたはコントロールパネルから **Yamaha Steinberg USB Driver** の設定画面を開きます。
3. 以下の目安で設定します。

| 項目 | 推奨設定 | 備考 |
| :--- | :--- | :--- |
| **Sample Rate** | **48 kHz** | 多くの `.nam` モデル・IR と相性がよく推奨（不一致時は Amp-rs が自動リサンプリング） |
| **Buffer Size** | **64 〜 128 samples** | 64 samples で最小遅延（約 1.3 ms 片道）。音切れ（Xruns）が出る場合は 128 または 256 に引き上げ |

---

## Step 2. AG03 / AG06 本機側の物理スイッチ設定

本機側で **「ギターの加工前ドライ音（生音）だけを PC へ送り、本体の内蔵エフェクトは通さない」** 設定にします。

### 機種別スイッチ対応表

| 設定項目 | AG03 / AG06（初代） | AG03MK2 / AG06MK2 | 設定値・ポイント |
| :--- | :--- | :--- | :--- |
| **ギター接続端子** | `Ch2 (GUITAR)` | `Ch2 (GUITAR)` | 標準フォーン（TS）ケーブルで接続 |
| **Hi-Z スイッチ** | `GUITAR` スイッチ | `GUITAR (Hi-Z)` スイッチ | **ON**（押し込む）にしてエレキギター用ハイインピーダンス入力へ切替 |
| **PC への出力切替** | `TO PC` スイッチ | `STREAMING OUT` スイッチ | **`DRY CH 1-2G`** に設定（※ `LOOPBACK` や `INPUT MIX` は不可） |
| **内蔵 DSP / AMP SIM** | `AMP SIM` / `EFFECT` | `AMP SIM` / `REVERB` | **OFF**（Amp-rs 側で処理するため） |
| **Ch2 入力ゲイン** | `GAIN` ノブ（Ch2） | `GAIN` ノブ（Ch2） | 強くピッキングしても `PEAK` LED が赤く点灯しないギリギリに調整 |

> **なぜ `DRY CH 1-2G` にするのか？**
> - `INPUT MIX` や `LOOPBACK` にすると、PC からの再生音や本体の内蔵エフェクト音まで再び Amp-rs に入力されてしまい、**ハウリングや二重音の原因**になります。
> - `DRY CH 1-2G` にすることで、Ch2 に繋いだギターの純粋なドライ信号だけを Amp-rs へ送ることができます。

### ダイレクトモニタリング（生音被り）の回避

AG03 / AG06 本体のヘッドホン端子からモニターする場合、本機の Ch2 ダイレクトモニター音が出ていると **「ギターの生音 ＋ Amp-rs の歪み音」が二重に聞こえます**。以下のいずれかで対処してください。

- **AG03 / AG06（初代）**: Ch2 のレベルノブ（またはフェーダー）を最小（`0`）にしても、`DRY CH 1-2G` はフェーダー前（プリフェーダー）の信号を PC へ送るため、Amp-rs へは正常に入力されます。PC からの戻り音は `USB`（PC 音量）ノブとヘッドホン音量で調整します。
- **AG03MK2 / AG06MK2**: `AG Controller` アプリ（または本体の Ch2 `MUTE` / レベル調整）で Ch2 の本体モニター出力をミュートまたは最小にし、PC からの戻り音（USB 出力）だけを聴く構成にします。
- **無線ヘッドセット等を使う場合（WASAPI ハイブリッド出力）**: AG 側のヘッドホンを使わないため、生音被りは発生しません。

---

## Step 3. Amp-rs の起動とオーディオ I/O 設定

1. [GitHub Releases](https://github.com/elpmas1625/Amp-rs/releases) からダウンロードした単体実行ファイル（`amp-rs-vX.Y.Z-windows-x86_64.exe`、解凍不要）をダブルクリックして起動します（Windows リリース版では余計なコンソールウィンドウは表示されません）。
   - ※ 初回起動時に Windows SmartScreen（「Windows によって PC が保護されました」）が表示された場合は、**「詳細情報」→「実行」** を選択してください。
2. 右上の **`Audio I/O ▼`** をクリックして、オーディオ設定パネルを開きます。

![Amp-rs メイン画面と Audio I/O 設定](./images/gui-main.png)

3. 各項目を確認・選択します。
   - **ASIO Input Device**: `Yamaha Steinberg USB ASIO` を選択
   - **Input Channel**: **`Ch 2 (Guitar Hi-Z · AG03/AG06)`** を選択
   - **Output Mode**:
     - AG03 / AG06 のヘッドホン・モニタースピーカーで聴く場合（推奨・最小遅延）: **`ASIO (AG03 / AG06 - Lowest Latency)`**
     - 無線ヘッドセット（Sony INZONE H9 等）や Windows 出力機器で聴く場合: **`WASAPI (Wireless / Windows Out)`** を選び、出力デバイスを指定
4. **`Apply & Reconnect`** をクリックし、上部ステータスが緑色の **`RUNNING`** になったことを確認します。

---

## Step 4. モデル・IR の読み込みと音出し確認

1. **アンプモデルの読み込み（`NAM AMP MODEL` カード）**
   - **`Load .nam...`** をクリックし、ご自身の `.nam` または `.namb` ファイルを選択します。
   - カード右上の **`ACTIVE`** バッジが点灯していることを確認します。
2. **キャビネット IR の読み込み（`CABINET IR` カード）**
   - **`Load IR (.wav)...`** をクリックし、ご自身のモノラル `.wav` キャビネット IR ファイルを選択します。
   - ※ キャビネット込みでキャプチャされたフルリグ（Full Rig）系 `.nam` モデルを使う場合は、IR カード右上の **`ACTIVE`** をクリックして **`BYPASS`** にしてください。
3. **入力・出力レベルの確認（`GAIN STAGING & LEVEL METERS`）**
   - ギターを弾いて **`Input (Ch2)`** と **`Output (Post)`** のレベルメーターが振れることを確認します。
   - **`CLIP`** や **`LIMIT`** インジケーターが点灯する場合は、`INPUT GAIN` / `OUTPUT VOL` ノブ（ダブルクリックで `0.0 dB` にリセット）または AG03 / AG06 側の Ch2 `GAIN` を下げてください。

### オプションエフェクト・チューナー・プリセットの活用

画面下部の **`OPTIONAL FX & TOOLS`** をクリックすると、内蔵エフェクトとユーティリティが展開されます。

![Amp-rs Optional FX & Tools 展開画面](./images/gui-fx-rack.png)

- **Pedals**: アンプ前段に最大 3 スロットのペダル用 `.nam` / `.namb` を直列接続（`Folder...` でフォルダ登録するとワンクリックで切替可能）
- **Gate & EQ**: ハイゲイン時のノイズを抑える **Noise Gate** と、**3-Band Tone Stack EQ**（Bass / Mid / Treble）
- **Delay & Reverb**: キャビネット後段の **Delay** & **Reverb (Freeverb)**
- **Tuner**: セント針メーター付きの **Chromatic Tuner (A4 = 440 Hz)**
  - **`Fretboard`** に切り替えると、弾いた単音またはコード（メジャー / マイナー / パワーコード、7 / maj7 / m7 / m7b5、dim / dim7、aug、sus2 / sus4）の名前と、その音が出る押弦位置を指板上に表示します。`Tuning` は Standard / 半音下げ / Drop D / 全音下げ / Drop C から選択できます（コード名は推定です。構成音が同じコードは最低音をルートとみなします）。
  - **`Capo`** を設定すると、カポより手前の位置を除いて表示し、フレット番号をタブ譜と同じくカポから数えます。コードは実際に鳴っている名前（例: `A`）と、押さえているフォーム（例: `G shape`）を表示します。
- **自動保存 & プリセット**:
  - 現在のデバイス設定・音色・画面レイアウトは終了時に `%APPDATA%\Amp-rs\config.json` へ**自動保存**され、次回起動時に自動復元されます。
  - 音色を複数使い分けたい場合は、画面右上の **`Save Preset`** / **`Load Preset`** で `.json` プリセットとして保存・読み込みできます。

### YouTube 練習セッション機能（公式 IFrame Player 準拠）

画面右上の **`YouTube ▼`** ボタンから **YouTube Practice Session** パネルを開くと、別ウィンドウの公式 YouTube プレイヤー（Microsoft Edge WebView2）でバッキングトラックや原曲動画を再生しながらセッションできます。

- **動画の読み込み**: 標準 URL（`youtube.com/watch?v=...`）、短縮 URL（`youtu.be/...`）、Shorts / 動画 ID を入力して **`Load & Play`** を押すと、公式 YouTube プレイヤーが可視ウィンドウで開きます。
- **練習支援機能**: 再生速度の変更（`0.5x`〜`1.5x`）、**A-B 区間リピート**（`Set A` / `Set B` / `Loop: ON`）、よく使う動画の履歴・ブックマーク保存に対応しています（保存されるのは URL・タイトル等のメタデータのみで、動画・音声データは保存しません）。
- **YouTube の音声とギター演奏の同時出力（オーディオ共存ガイド）**:
  - YouTube プレイヤーの音声は Windows 標準オーディオ（WASAPI 共有モード）へそのまま出力され、Amp-rs 側でキャプチャや再処理を行わないため、ギター DSP の低遅延・音切れ防止に影響しません。
  - **Yamaha Steinberg USB ASIO（AG03 / AG06）**: マルチクライアント対応のため、ASIO 出力のまま YouTube の音声と自然にミックスして聴けます（AG 本体の `TO PC` / `STREAMING OUT` は必ず **`DRY CH 1-2G`** のままにしてください）。
  - **排他 ASIO のみ対応のインターフェースで YouTube の音が鳴らない場合**: 画面右上の **`Audio I/O`** から Output Mode を **`WASAPI (Wireless / Windows Out)`** に切り替えて **`Apply & Reconnect`** を押すと、OS 側でギター音と YouTube 音がミックスされます。

### ギター録音・再生＆メトロノーム機能（1 人マルチパート練習対応）

画面右上の **`Rec / Metro ▼`** ボタンから **RECORDER & METRONOME** パネルを開くと、Amp-rs 上で自分のギター演奏を手軽に録音・再生し、1 人で複数パートの重ね弾き練習ができます。

- **録音対象はギター演奏音のみ（規約遵守・クリーン録音）**:
  - Amp-rs はギター DSP チェーン出力直後（メトロノーム音・再生トラック音とミックスする前段）のみを録音します。**YouTube 動画の音声、Windows システム音声、メトロノームのクリック音、再生中トラックの音は一切録音されません。**
  - AG03 / AG06 等のオーディオインターフェース側で `LOOPBACK` や `INPUT MIX` が有効になっていると PC 音声がハードウェア入力に混入するため、必ず **`DRY CH 1-2G`**（`LOOPBACK` OFF）にして使用してください。
- **サンプル正確なメトロノーム（録音・再生自動同期）**:
  - オーディオコールバック内のサンプルカウンタ基準でクリック音を生成するため、ジッターのない正確なリズムで練習・録音できます。BPM（40〜240、Tap Tempo 対応）、拍子（`4/4`, `3/4`, `2/4`, `6/8`）、カウントイン（`Off` / `1 Bar` / `2 Bars`）を設定可能です。
  - 録音開始時の BPM・拍子はサイドカー JSON（`*.amprec.json`）として `.wav` と一緒に保存され、トラック再生時に **Sync to Track BPM** を有効にしておくと録音時と同じ BPM で自動的に同期再生されます。
- **重ね弾き＆YouTube マルチパートセッション**:
  - 録音したトラック（ギター1）を再生しながらリアルタイムにギター2を重ね弾きできます。さらに **YouTube Practice Session** と併用することで、「YouTube 動画 ＋ 録音トラック（ギター1） ＋ リアルタイム演奏（ギター2）」を同時に聴きながら練習できます（**Sync Play / Sync Rec** およびミリ秒単位の **Offset** 微調整に対応）。

---

## トラブルシューティング

### 音が出ない / `No ASIO audio device found` と表示される
- **ドライバー未導入**: Step 1 の `Yamaha Steinberg USB Driver` がインストールされているか確認してください。
- **排他ロック**: DAW や他の ASIO アプリが同時に AG03 / AG06 を掴んでいないか確認し、閉じてから **`Refresh Devices`** → **`Apply & Reconnect`** を試してください。
- **入力チャンネル違い**: `Audio I/O` パネルで **`Ch 2 (Guitar Hi-Z · AG03/AG06)`** が選ばれているか確認してください。
- **入力メーターが全く振れない**: 本機の `TO PC` / `STREAMING OUT` が `DRY CH 1-2G` になっているか、ギター本体のボリュームやシールド接続を確認してください。

### 生音（クリーン音）とアンプ音が二重に聞こえる
- 本機のダイレクトモニタリングが有効になっています。Step 2 の「ダイレクトモニタリング（生音被り）の回避」を参照し、Ch2 の本体モニター出力を絞るかミュートしてください。
- 本機の `TO PC` / `STREAMING OUT` が `INPUT MIX` や `LOOPBACK` になっていないかも確認してください。

### 「プチプチ」と音切れする・ノイズが混じる（Xruns が増える）
- 上部ステータスバーの **Xruns** カウントが増えている場合、オーディオバッファが小さすぎる可能性があります。
- **Yamaha Steinberg USB Driver** のコントロールパネルで Buffer Size を一段階大きく（例: `64` → `128` または `256` samples）変更してから **`Apply & Reconnect`** を押してください。
- ノート PC の場合は電源プランを「高パフォーマンス」にするか AC アダプターを接続してください。

### 音が極端にチリチリする／こもる
- **チリチリする（高域が耳に痛い）**: アンプ単体（Head / Amp-only）の `.nam` モデルに対して、キャビネット IR（`.wav`）が読み込まれていないか `BYPASS` になっている可能性があります。`CABINET IR` カードで IR を読み込み `ACTIVE` にしてください。
- **こもる（低域がボワつく）**: キャビネット込み（Full Rig）の `.nam` モデルに対して、さらにキャビネット IR を二重適用している可能性があります。`CABINET IR` を `BYPASS` にして変化を確認してください。

### 無線ヘッドセット（WASAPI 出力モード）で音が出ない・遅延が気になる
- `Audio I/O` パネルで Output Mode を **`WASAPI (Wireless / Windows Out)`** に切り替え、ドロップダウンから対象デバイスを選択して **`Apply & Reconnect`** をクリックしてください。
- Windows の「サウンド設定」で対象デバイスの既定の形式が **48000 Hz** になっているとリサンプリング負荷が減り安定します。
- ※ Bluetooth 接続はコーデック由来の遅延が大きいため、無線利用時は 2.4 GHz 低遅延ドングル接続のヘッドセット、最小遅延を求める場合は AG03 / AG06 本体の **ASIO 出力** をおすすめします。
