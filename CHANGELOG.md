# WordPuppi Desktop — Changelog

## 0.1.76

- **New logo:** the app icon and the logo inside the app show the new smiling
  WordPuppi face.

## 0.1.75

- **Locked forms:** one entry that cannot be opened no longer hides the other
  entries on the page (AB#1299).

## 0.1.74

- **Vault Keychain honesty on macOS:** probe macOS Data Protection Keychain
  availability without prompting and report the actual storage backend on key
  enrollment, labeling desktop keys as **Desktop Keychain** (instead of
  **Touch ID**) when Data Protection Keychain entitlements are unavailable.

## 0.1.73

- **Locked forms & Double-Lock Vault (`dlk:v2`):** lock form submissions with
  post-quantum hybrid customer encryption (X25519 + ML-KEM-768) so only your
  vault keys can read them (AB#1208, AB#1209, AB#1210, AB#1252, AB#1253,
  AB#1281).
- **Branded member emails:** customize newsletter, welcome, and sign-in email
  templates in Theme → Emails and Members → Emails with live desktop/mobile
  previews and Baxter support (AB#1201).
- **Post editor:** re-crop a post's feature image with mouse or keyboard
  (AB#574), and keep HTML typed in the Source tab intact across saves (AB#575).
- **Site safety & polish:** read site content while a build runs (AB#1246),
  resume fenced builds (AB#1245), safer media deletion warnings (AB#1038),
  and Site health timing improvements (AB#1248).

## 0.1.72

- Settings: a **Search** box filters the sections by name and by the fields
  inside them (AB#1205). The AI sections now sit in the **Account** group, and
  the list fits a laptop screen without scrolling.
- Settings asks *Discard unsaved changes?* before switching section or closing
  with unsaved edits (AB#1174). **Log out** is pinned under the list.
- The site's **Content database** section has a **Manage database connections**
  button, and the duplicate database card is gone (AB#1177).
- Email: save without testing, see the last test result inline, read the mail
  server's own reason when a test fails, and pick Resend or Mailgun presets.
  One test email a minute (AB#420).
- Database connections to private or local hosts are refused, and errors are
  plain sentences instead of driver text (AB#1190, AB#1192).
- Custom field slugs follow the same rule as the server (AB#1196); migration
  screens refresh when a job ends and Posts/Pages say when the database is
  moving (AB#1195); the ActivityPub card says "coming soon" (AB#1197).

## 0.1.68

- Linux AppImage starts on newer distros (Ubuntu 24.04+/Mesa 26): it no longer
  bundles old Wayland/X client libraries that made it abort with
  "Could not create default EGL display: EGL_BAD_PARAMETER".

## 0.1.67

- Windows x64 alpha installer (`WordPuppi_0.1.67_x64-setup.exe`) on the GitHub
  release, auto-updating (AB#776). It is not code-signed yet (AB#777), so
  SmartScreen warns "Windows protected your PC" — click More info → Run anyway.
- Release notes now say which file is for which OS; the Linux and Windows
  builds are labelled alpha (AB#778).

## 0.1.66

- Linux x64 builds for the first time: AppImage (auto-updates), .deb and .rpm
  on the GitHub release (AB#775/776). Needs webkit2gtk-4.1 (Ubuntu 22.04+,
  Debian 12+, Fedora 37+).
- Windows and Linux fixes: the terminal dock opens %COMSPEC% on Windows,
  Ctrl+` toggles the dock off macOS, and "Check for Updates…" sits in the one
  Help menu instead of a second one (AB#773).
- Windows installers are built but not published until they are code-signed
  (AB#777).

## 0.1.49

- Baxter, your AI co-editor (AB#645, lean v1): a right-rail chat on every site
  page (toggle in the sidebar footer) that can write and edit posts and pages,
  tweak the theme, schedule barks, queue posts to connected platforms, connect
  platforms, and build/deploy the site — through the same tools the MCP
  server exposes. Deletes, deploys and anything that leaves WordPuppi pause
  for an Approve/Reject card. Chat history lives in the site's content DB.
  Streams over the desktop's native HTTP (no shell changes needed).

## 0.1.46

- API keys moved to Account → API Keys (`/account/api-keys`); the old per-site
  path redirects there. Keys are per-user, not per-site (AB#654).
- Copy now actually reports the truth: one shared clipboard helper (awaited,
  execCommand fallback, error toast) and a "Copied ✓" pill only after the write
  resolves. View reveals the full key with Copy (AB#655).
- Rotate: mints a replacement key and revokes the old one in one step; Revoke
  now confirms and revoked keys read as terminal (AB#656, AB#654).

## 0.1.45

- No functional change. This release exists to exercise the GitHub update path
  end to end: 0.1.44 was the first build that checks GitHub first, so 0.1.45 is
  the first update it can actually pull from there.

## 0.1.44

- Updates are now checked and downloaded from the GitHub Releases page
  (github.com/wordpuppi/wpp-desktop) as the primary source, with
  updates.wordpuppi.com kept as an automatic fallback. Builds 0.1.43 and
  earlier keep using updates.wordpuppi.com — the endpoint list is baked in at
  build time and cannot be changed retroactively.

## 0.1.43

- Releases are now published to GitHub as well as the update endpoint
  (github.com/wordpuppi/wpp-desktop). The auto-updater is unchanged: every
  build still polls updates.wordpuppi.com, and GitHub is a second copy.
- Source for this package is mirrored to that same public repo.

## 0.1.0 — first signed release

- First codesigned + notarized macOS build published to updates.wordpuppi.com.
- Tauri v2 shell wrapping the wpp-admin webview, env picker, Claude PTY dock,
  local-save plumbing, external-link opener.
- Auto-update via the Tauri updater against the staging updates endpoint.
