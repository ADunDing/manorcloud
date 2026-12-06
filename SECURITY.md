# Security policy

## Reporting a vulnerability

Please report security problems privately through GitHub:
**Security → Report a vulnerability** on this repository.
Don't open a public issue for them.

Include what you found, how to reproduce it, and the ManorCloud version
(`manorcloud --version`). You'll get a reply as soon as possible, and a fix will be
released before the details are made public.

## Supported versions

Only the latest release receives security fixes.

## How ManorCloud is checked

| Area            | Tool                          | What it does                                                                                               |
|-----------------|-------------------------------|------------------------------------------------------------------------------------------------------------|
| Code            | CodeQL                        | Static analysis that follows how data flows to find injection, path traversal and similar bugs             |
| Code            | cargo-fuzz                    | Feeds large amounts of random input to file name checks, path parsing and more, to find crashes and errors |
| Code            | cargo clippy                  | Catches common mistakes and poor patterns in Rust code                                                     |
| Code            | `unsafe_code = "deny"`        | Unsafe code is forbidden unless each use is marked explicitly, so it stands out in review                  |
| Dependencies    | cargo-deny                    | Known vulnerabilities, licenses and sources of Rust crates                                                 |
| Dependencies    | npm audit                     | Known vulnerabilities in the frontend build tools                                                          |
| Dependencies    | dependency-review             | Checks crates added or upgraded in a pull request                                                          |
| Dependencies    | Dependabot                    | Opens pull requests to update vulnerable or outdated dependencies                                          |
| Container image | Trivy (before release)        | Stops a release if a fixed HIGH or CRITICAL vulnerability is found                                         |
| Container image | Trivy (daily)                 | Scans the published image for vulnerabilities disclosed after release                                      |
| Supply chain    | zizmor                        | Checks the workflows for excessive permissions and injectable patterns                                     |
| Supply chain    | Scorecard                     | Rates the project's security practices                                                                     |
| Supply chain    | SBOM                          | Lists every package in the program, so you can check whether a new vulnerability affects it                |
| Supply chain    | Attestations                  | Let you verify that the program and image were built by this repository's CI                               |
| Supply chain    | Actions pinned to commit SHAs | A moved version tag can't run different code in the workflows                                              |

