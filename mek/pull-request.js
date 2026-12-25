// What mek (tinkworks/mek) checks on a pull request to tinkworks/pgmig, beside .github/workflows/ci.yml.
// Shadow only: mek posts these checks and nothing requires them; ci.yml's checks stay the required
// ones until mek can run the jobs that need a machine (tinkworks/mek#49, #50).
//
// mek runs this file as it is on the default branch, on the files as they would be after the merge.
// Only the functions that need no machine are here. They read the repository through GitHub's API:
// nothing builds and no script runs.

// `plan`'s lists are `nothing` and the `paths` of `[check.rust]` in ci-verdict.toml, copied by hand:
// scripts/check-mek-plan.sh (CI job `policy`) fails when they differ. A path that neither covers runs every check.
const { rust } = await plan({
  nothing: [
    "*.md",
    ".claude/**",
    ".github/dependabot.yml",
    ".shellcheckrc",
    "LICENSE*",
    "_typos.toml",
    "docs/**",
  ],
  check: {
    rust: {
      paths: [
        ".cargo/**",
        ".config/**",
        ".github/workflows/*.yml",
        ".gitignore",
        "Cargo.lock",
        "Cargo.toml",
        "Makefile",
        "apps/**",
        "bacon.toml",
        "ci/**",
        "clippy.toml",
        "corpus/**",
        "crates/**",
        "deny.toml",
        "examples/**",
        "mek/**",
        "repo-rules.toml",
        "rust-toolchain.toml",
        "rustfmt.toml",
        "scripts/**",
      ],
    },
  },
});

await Promise.all([
  // Compiles nothing.
  repoRules(),
  lockRules({ when: rust }),
]);
