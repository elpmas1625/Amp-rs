---
name: git-branch-workflow
description: >-
  Best-practice Git branching, commit, PR/CI merge, Issue-tracking, and SemVer
  release tagging workflow for Amp-rs (GitHub Flow with required CI checks,
  traceable --no-ff merges, Conventional Commits, and annotated release tags).
  Activate this skill whenever starting work on an Issue, creating or naming a
  branch, committing changes, opening or merging a PR into master, closing
  Issues, or preparing and tagging a release.
---

# Git Branch, CI & Release Workflow Guidelines

Amp-rs におけるブランチ運用・コミット・PR／CI マージ・Issue 追跡・リリース＆タグ運用の標準手順です。
**GitHub Flow** をベースに、CI による自動検証と後から変更履歴・Issue・リリースの対応関係を明確に追跡できる運用ルールを定めます。

---

## 1. 基本方針（GitHub Flow + CI Gate）

- **`master` は常にビルド可能・テスト通過済み・リリース可能な状態を維持する**。
- 機能追加・バグ修正・ドキュメント更新・設定変更は、原則として **`master` へ直接コミット／直接プッシュせず**、必ず最新の `master` からトピックブランチを切って作業し、**Pull Request 経由**でマージする。
- `master` へのマージには GitHub Actions CI（`.github/workflows/ci.yml` の `Test & Lint (Windows)`：`cargo fmt`・`cargo clippy`・`cargo test`）の通過を必須条件とする。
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
| `chore` | ビルド・CI・リリース設定・スキル／開発環境整備 | `chore/issue-9-ci-and-release-workflow` |

---

## 3. コミット規約（Conventional Commits）

- 1 行目は `<type>: <imperative summary>` の形式で簡潔に書く（英語・現在形・末尾ピリオドなし）。
  - 例: `feat: add persistent app config with startup restore`
  - 例: `fix: hide console window in Windows release GUI builds`
  - 例: `docs: add AG03/06 quickstart guide and refresh README`
  - 例: `chore: add GitHub Actions CI and release workflows`
- 破壊的変更（設定形式や CLI の非互換変更など）がある場合は `<type>!: <summary>` とし、本文に `BREAKING CHANGE:` を記載する。
- 1 コミットには 1 つの論理的な変更をまとめ、ビルドが壊れた途中状態のコミットは残さない。
- 複雑な変更や設計判断がある場合は、空行のあとに本文（背景・変更点・確認内容）を記載する。

---

## 4. 作業開始から PR マージ・Issue クローズまでの手順

### Step 1: 最新の `master` からブランチを作成

```powershell
git checkout master
git pull --ff-only origin master
git checkout -b <type>/issue-<number>-<short-summary>
```

### Step 2: 実装・ローカル検証

PR 作成前に、CI と同じ検証をローカルで実行する。

- Rust コードを変更した場合:
  - `cargo fmt --all -- --check`（必要に応じて `cargo fmt --all`）
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo test --locked`
  - リリースビルド・GUI・配布に関わる変更時は `cargo build --release`
- ドキュメント・リリースノート・UI 文言を変更した場合:
  - `docs-and-release-guidelines` スキルのチェックリストを確認する。

### Step 3: プッシュと Pull Request 作成

```powershell
git push -u origin <type>/issue-<number>-<short-summary>
gh pr create --base master --fill
```

- PR 本文には必ず **`Closes #<number>`**（バグ修正時は `Fixes #<number>` も可）を含め、マージ時に GitHub 側で自動的に Issue が `closed (completed)` へ遷移し、該当 PR・コミットと紐づくようにする。
- GitHub Actions の **`Test & Lint (Windows)`** がすべて緑（PASS）になるのを待つ。

### Step 4: `master` へのマージと後片付け

- Issue 対応の区切りを `git log --graph` および GitHub 上で後から追跡できるよう、PR マージ方式は **Create a merge commit（`--no-ff` 相当）** を使用する。
  ```powershell
  gh pr merge <pr-number> --merge --delete-branch
  ```
- ローカルの `master` を最新化し、不要になったローカル作業ブランチを整理する。
  ```powershell
  git checkout master
  git pull --ff-only origin master
  git branch -d <type>/issue-<number>-<short-summary>
  ```
- GitHub 上で対象 Issue が `closed` になっていることを確認する。

---

## 5. マージ後のリリース判断・バージョニング・タグ運用

`master` へのマージ完了後、**変更内容に応じてリリースの要否とバージョン番号を判定**する。

### 5.1 リリース要否と SemVer バージョン判定（Conventional Commits 準拠）

| マージされた変更の種別 | バージョン更新 | リリース実施 |
| :--- | :--- | :--- |
| 破壊的変更（`feat!:` / `BREAKING CHANGE`） | **Major** (`vX+1.0.0`) | 実施する |
| ユーザー向けの後方互換な新機能・改善（`feat:`） | **Minor** (`vX.Y+1.0`) | 実施する |
| ユーザー向けのバグ修正・セキュリティ修正（`fix:`） | **Patch** (`vX.Y.Z+1`) | 実施する |
| `docs:` / `chore:` / `ci:` / `test:` / `refactor:` のみ（配布バイナリ挙動に影響なし） | 変更なし | **原則スキップ**（ユーザーが明示的にリリースを指示した場合のみ実施） |
| 公開前検証・先行テスト版 | プレリリース (`vX.Y.Z-rc.1`) | 必要に応じて実施（GitHub Release 上は Pre-release 扱い） |

※ 複数の変更が溜まってからまとめてリリースする場合は、前回タグ以降のコミットに含まれる最も大きい変更種別（Major > Minor > Patch）を採用する。

### 5.2 バージョン更新と注釈付きタグ（Annotated Tag）によるリリース手順

リリースを実施すると判定した場合は、以下の手順で行う。

1. **バージョン整合の事前更新（`Cargo.toml` / `Cargo.lock`）**
   - リリース用ブランチ（例: `chore/release-vX.Y.Z`）または機能 PR 内で `Cargo.toml` の `version = "X.Y.Z"` を新バージョンへ更新し、`cargo check`（または `cargo test`）で `Cargo.lock` も同期する。
   - PR 経由で CI を通して `master` にマージする。
   - **重要**: `.github/workflows/release.yml` はタグ名 `vX.Y.Z` と `Cargo.toml` の `version` が一致することを検証するため、必ず一致させてからタグを打つ。

2. **最新の検証済み `master` に注釈付きタグを付与してプッシュ**
   - 軽量タグ（`git tag vX.Y.Z`）ではなく、必ず **注釈付きタグ（`git tag -a`）** を使用する。
   ```powershell
   git checkout master
   git pull --ff-only origin master
   git tag -a vX.Y.Z -m "Release vX.Y.Z"
   git push origin vX.Y.Z
   ```

3. **自動ビルド＆公開（`.github/workflows/release.yml`）の確認**
   - `v*` タグのプッシュにより GitHub Actions の **Release** ワークフローが自動起動し、以下を実行する：
     1. タグ名と `Cargo.toml` バージョンの一致検証
     2. `cargo test --locked` の実行
     3. `scripts/package-release.ps1 -Version vX.Y.Z -Build` による成果物生成（単体 `.exe`、ポータブル `.zip`、`SHA256SUMS.txt`）
     4. GitHub Release の作成および成果物の添付（`-rc.N` 等のハイフン付きタグは自動で Pre-release として公開）

4. **リリースノートの最終確認**
   - 公開された GitHub Release の説明文を確認し、必要に応じて日本語サマリーや変更点を追記する。
   - リリースノートの記載時は、必ず `docs-and-release-guidelines` スキル（第三者配布サイトへの誘導禁止等）を遵守する。

---

## 6. マージ・リリース前チェックリスト

1. `master` に直接コミットせず、命名規則に沿った作業ブランチ上で実装したか。
2. `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --locked` がすべて通過しているか。
3. PR 本文に `Closes #<number>` が含まれ、GitHub Actions の `Test & Lint (Windows)` が PASS しているか。
4. 不要な一時ファイルや意図しない差分（`git status` / `git diff`）が混入していないか。
5. マージ後、対応する GitHub Issue が正しくクローズ・リンクされているか。
6. リリースが必要な変更の場合、`Cargo.toml` / `Cargo.lock` のバージョンを一致させた上で `master` に注釈付きタグ `vX.Y.Z` を打ち、Release ワークフローの成功とリリースノート内容を確認したか。
