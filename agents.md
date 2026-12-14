# Agent instructions

Run `cargo bake agent:context:install` to install dependency context and skills. Use `cargo bake agent:context:list` and `cargo bake agent:context:show` to discover guidance, and follow the relevant installed Base skills under `.agents/skills/`.

Read `context/architecture.md` before changing the kernel, the selector or the network protocols: it records the design, the principles and the milestones. `context/hermit.md` records what the Hermit proof of concept established.

Before planning or changing behavior, discover and read applicable `design/*.md`. Use `base-design-review` to assess plans and changes, and `base-design-author` when user requirements are introduced, changed, or removed. Review design compliance before opening or updating a pull request.

Use `base-security-audit` when reviewing code for security issues, and record each review in `security/audit-*.md`. Use `base-security-advisory` for vulnerability reports and for findings that may warrant an advisory. Before reporting a security finding, read the relevant `// SECURITY:` comments and `design/*.md`.

The kernel, `base-kernel-system` (`crates/system`), builds only for `x86_64-unknown-hermit` and compiles to nothing on the host, so it is tested by booting: `./test.sh [--release]` boots every example in QEMU with KVM and checks its result, and pings the `network` example when the `bktap0` tap device exists (see `readme.md`). The host's coverage gate, `cargo bake test:coverage --all-targets true`, measures the protocols of `base-kernel-net` (`crates/net`), which require 100% region coverage like any Base crate; keep logic that can run on the host out of the kernel and in covered code. CI runs both; see `.github/workflows/test.yml`.
