# Build Instructions

This guide covers how to set up the development environment and build Handless from source.

## Prerequisites

- [Rust](https://rustup.rs/) (latest stable)
- [Bun](https://bun.sh/) package manager
- [Node.js](https://nodejs.org/) 22 LTS or newer for Playwright. On Apple Silicon, use the arm64 build.
- [Tauri Prerequisites](https://tauri.app/start/prerequisites/)
- Xcode Command Line Tools: `xcode-select --install`

## Setup Instructions

### 1. Clone the Repository

```bash
git clone git@github.com:ElwinLiu/handless.git
cd handless
```

### 2. Install Dependencies

```bash
bun install --frozen-lockfile
```

### 3. Start Dev Server

```bash
bun run tauri dev
```
