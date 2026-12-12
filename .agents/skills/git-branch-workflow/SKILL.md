---
name: git-branch-workflow
description: >-
  Best-practice Git branching, commit, merge, and Issue-tracking workflow for
  Amp-rs (GitHub Flow with traceable --no-ff merges and Conventional Commits).
  Activate this skill whenever starting work on an Issue, creating or naming a
  branch, committing changes, merging into master, or closing Issues.
---

# Git Branch & Issue Workflow Guidelines

Amp-rs におけるブランチ運用・コミット・マージ・Issue 追跡の標準手順です。
**GitHub Flow** をベースに、後から変更履歴と Issue の対応関係を明確に追跡できる運用ルールを定めます。

---

## 1. 基本方針（GitHub Flow）

- **`master` は常にビルド可能・リリース可能な状態を維持する**。
- 機能追加・バグ修正・ドキュメント更新・設定変更は、原則として **`master` へ直接コミットせず**、必ず最新の `master` からトピックブランチを切って作業する。
- 1 ブランチ = 1 Issue（または 1 つの明確な目的）とし、小さく短命に保つ。
- すでに `origin/master` へプッシュ済みの履歴に対する強制プッシュ（`--force`）は原則禁止（やむを得ない履歴修復時は必ず事前確認の上 `--force-with-lease` のみ使用）。

---

## 2. ブランチ命名規則

小文字のケバブケース（`kebab-case`）を使用し、Issue 番号を含めて追跡性を高めます。

- **Issue に紐づく作業**: `<type>/issue-<number>-<short-summary>`
- **Issue に紐づかない保守作業**: `<type>/<short-summary>`

| `<type>` | 用途 | 例 |
| :--- | :--- | :--- |
| `feat` | 新機能・機能改善（`enhancement`） | `feat/issue-2-gui-redesign` |
| `fix` | バグ修正（`bug`） | `fix/issue-1-hide-console` |
| `docs` | ドキュメント・README・ガイド整備（`documentation`） | `docs/issue-4-readme-quickstart` |
| `refactor` | 外部仕様を変えない内部リファクタリング | `refactor/dsp-ringbuf-cleanup` |
| `chore` | ビルド・CI・リリース設定・スキル／開発環境整備 | `chore/issue-5-release-packaging` |

---

## 3. コミット規約（Conventional Commits）

- 1 行目は `<type>: <imperative summary>` の形式で簡潔に書く（英語・現在形・末尾ピリオドなし）。
  - 例: `feat: add persistent app config with startup restore`
  - 例: `fix: hide console window in Windows release GUI builds`
  - 例: `docs: add AG03/06 quickstart guide and refresh README`
- 1 コミットには 1 つの論理的な変更をまとめ、ビルドが壊れた途中状態のコミットは残さない。
- 複雑な変更や設計判断がある場合は、空行のあとに本文（背景・変更点・確認内容）を記載する。

---

## 4. 作業開始からマージ・Issue クローズまでの手順

### Step 1: 最新の `master` からブランチを作成

```powershell
git checkout master
git pull --ff-only origin master
git checkout -b <type>/issue-<number>-<short-summary>
```

### Step 2: 実装・ローカル検証

マージ前に、変更内容に応じた検証を必ず実行する。

- Rust コードを変更した場合:
  - `cargo fmt --check`（必要に応じて `cargo fmt`）
  - `cargo test`
  - `cargo clippy --all-targets`（警告が増えていないことを確認）
  - リリースビルド・GUI・配布に関わる変更時は `cargo build --release`
- ドキュメント・リリースノート・UI 文言を変更した場合:
  - `docs-and-release-guidelines` スキルのチェックリストを確認する。

### Step 3: `master` へのマージ（追跡可能な `--no-ff` マージ）

Issue 対応の区切りを `git log --graph` および GitHub 上で後から追跡できるよう、**`--no-ff`（No Fast-Forward）** でマージコミットを作成する（GitHub PR を使う場合は「Create a merge commit」）。

マージコミットメッセージ（または PR 本文）には必ず **`Closes #<number>`**（バグ修正時は `Fixes #<number>` も可）を含め、GitHub 側で自動的に Issue が `closed (completed)` へ遷移し、該当コミットと紐づくようにする。

```powershell
git checkout master
git pull --ff-only origin master
git merge --no-ff <type>/issue-<number>-<short-summary> -m "Merge branch '<type>/issue-<number>-<short-summary>'" -m "Closes #<number>"
```

※ マージ時にコンフリクトが発生した場合は、作業ブランチ側で `master` を取り込むか rebase して解消し、Step 2 の検証を再実行してからマージする。

### Step 4: リモートへのプッシュと後片付け

```powershell
git push -u origin <type>/issue-<number>-<short-summary>
git push origin master
```

- プッシュ後、GitHub 上で対象 Issue が `closed` になっていることを確認する。
- マージ完了した作業ブランチは、`master` のマージコミットで履歴が保持されるため、不要になったローカルブランチは `git branch -d <branch>` で整理してよい（リモートブランチを残すか削除するかはプロジェクトの運用に合わせる）。

---

## 5. リリース・タグ運用

- リリース用タグは **セマンティックバージョニング**（`vX.Y.Z`、プレリリースは `vX.Y.Z-rc.N`）を使用する。
- タグは必ず検証済みの `master` 上のコミットに対して付与する。

---

## 6. マージ前チェックリスト

1. `master` に直接コミットせず、命名規則に沿った作業ブランチ上で実装したか。
2. `cargo test` 等のローカル検証がすべて通過しているか。
3. `--no-ff` マージコミット（または PR）に `Closes #<number>` が含まれているか。
4. 不要な一時ファイルや意図しない差分（`git status` / `git diff`）が混入していないか。
5. プッシュ後、対応する GitHub Issue が正しくクローズ・リンクされているか。
