# Luxion Management

Luxion is an open-source Windows desktop workspace. Choose Codex or Antigravity for individual tasks, request a task plan, and pass selected results between them. In a plan, you review the scope and explicitly start each task when its dependencies are done.

**Public Preview · Windows x64 · Thai interface**

[Download the Windows x64 preview](https://github.com/sawasdichai123/luxion-management/releases)

## Getting started

1. Download the Windows x64 ZIP and its `SHA256SUMS.txt` from GitHub Releases. Compare the ZIP hash with `Get-FileHash <zip-path> -Algorithm SHA256`, then extract it. If Windows reports a missing `VCRUNTIME140.dll`, install the official [Microsoft Visual C++ x64 Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist/).
2. Open `luxion-management.exe` and select a workspace folder. Luxion starts in simulation mode.
3. Select GPT or Antigravity and send a message, or choose **เสนอแบ่งงาน** to try the planner. Simulation uses local mock CLIs and requires no provider account, API key, or AI quota.

### Live mode

Install the official CLI for each provider you want to use. Sign in to each CLI with your own eligible subscription. The two CLIs are installed separately from Luxion.

| Provider | Setup | Public Preview permissions |
| --- | --- | --- |
| Codex | Install the [Codex CLI](https://learn.chatgpt.com/docs/codex/cli) and run `codex login` with ChatGPT. Luxion checks eligible personal Plus or Pro-family accounts. In ChatGPT Usage settings, turn off automatic credit reload, confirm the credit balance is zero, and turn off permission to use banked resets if offered. | Read-only or workspace write |
| Antigravity | Install the [Antigravity CLI](https://antigravity.google/docs/install/) and run `agy login` with Google OAuth. The account must expose both required Gemini quota windows and support `gemini-4-hydrogen-medium`. | Read-only. Luxion blocks incompatible hooks or other integrations when it cannot verify the effective permissions. |

In Luxion, switch to **โหมดจริง**, open **บัญชีและโควต้า**, check the selected account, and confirm the run. A readiness check is required for each live run. Live AI requests use the selected account's included quota and require network access. Luxion disables Antigravity credit overages per run and blocks Codex if it cannot verify zero credits and available included quota. For Codex, the user confirms the automatic reload setting in Luxion after checking it in ChatGPT.

## Data and permissions

Luxion stores chat history, task plans, and results in `%LOCALAPPDATA%\Luxion\history.sqlite3`. In live mode the selected CLI can receive prompts and user-approved handoffs, and can access files as allowed by its permission mode. Start with a disposable project when you are trying live workspace writes. Each CLI manages its own sign-in credentials.

## Build from source

Use Windows x64, [Rust stable](https://rust-lang.org/tools/install/), and Microsoft C++ Build Tools with the Windows SDK. From the repository root:

```powershell
cargo run --locked
cargo test --locked
.\scripts\verify-release.ps1
.\scripts\package-preview.ps1 -PreviewVersion 0.2.1-preview.1
```

The ordinary test command and GitHub Actions use mock CLIs. Live tests are opt-in and consume the signed-in account's quota.

## เริ่มใช้งาน

ดาวน์โหลด ZIP สำหรับ Windows x64 จาก [Releases](https://github.com/sawasdichai123/luxion-management/releases) แตกไฟล์แล้วเปิด `luxion-management.exe` เลือกโฟลเดอร์โปรเจกต์และลองแชตหรือเสนอแบ่งงานในโหมดจำลองได้ทันที สำหรับโหมดจริง ให้ติดตั้ง CLI ทางการ ลงชื่อเข้าด้วยบัญชีของตัวเอง และตรวจบัญชีกับโควต้าก่อนส่งแต่ละงาน

## Licensing and support

The source code and documentation are under the [MIT License](LICENSE). The [Luxion logo has separate terms](assets/LOGO-LICENSE.md). The release ZIP includes third-party notices for its bundled components.

Use [GitHub Issues](https://github.com/sawasdichai123/luxion-management/issues) for usage questions and ordinary bugs. Report vulnerabilities using the [security policy](SECURITY.md).
