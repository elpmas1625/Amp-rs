---
name: docs-and-release-guidelines
description: >-
  Guidelines for writing and updating documentation, release notes, changelogs,
  README files, and user-facing messages in Amp-rs. Activate this skill whenever
  drafting or editing release notes, README.md, docs, CLI help text, or UI
  guidance text to avoid directing users to third-party asset distribution sites.
---

# Documentation & Release Notes Guidelines

Amp-rs のリリースノート、README、ドキュメント、CLI/GUI の案内文言を作成・更新する際は、以下のガイドラインに従ってください。

## 1. 第三者リソースの入手先誘導を行わない

本リポジトリに同梱していないアセット（`.nam` / `.namb` モデルファイル、`.wav` キャビネット IR ファイル等）について、特定の外部配布サイトへのリンクやダウンロード・入手を促す記述を含めないでください。

外部サイトのコンテンツ、ライセンス、安全性、可用性について本プロジェクトは責任を負えないためです。

### 適用対象

- GitHub Releases 等のリリースノート・変更履歴（CHANGELOG）
- `README.md` およびその他のドキュメント
- CLI のヘルプ・エラーメッセージ・標準出力メッセージ
- GUI 上のラベル・ツールチップ・ダイアログ文言

### 表現ルール

- **避ける表現**:
  - 特定の第三者モデル／IR 配布サイトへのリンクを貼る
  - 「〇〇（外部サイト名）等から別途入手／ダウンロードしてください」といった入手先の案内・推奨を行う
- **推奨する表現**:
  - 「`.nam` モデルファイルや `.wav` キャビネット IR ファイルは同梱していません。ご自身のモデル・IR ファイルを用意して読み込んでください。」
  - 「任意の `.nam` / `.wav` ファイルを指定して読み込みます。」

### 対象外（記載してよいもの）

- 本プロジェクトが直接依存しているオープンソースクレートのクレジット・ライセンス表記（`Third-Party Notices & Trademarks` 等）
- ビルド要件やライセンス上の帰属表示に必要な公式参照

## 2. 公開前チェックリスト

文章の作成・更新を終える前に、以下を確認してください。

1. `.nam` / `.wav` 等の外部アセットについて、特定の配布サイト名や URL、入手誘導の表現が含まれていないか。
2. リリースノートや変更概要に、第三者配布サイトへのリンクやダウンロード手順が紛れ込んでいないか。
3. 同梱していないファイルへの言及は、「ユーザー自身が用意したファイルを読み込む」という中立的な表現になっているか。
