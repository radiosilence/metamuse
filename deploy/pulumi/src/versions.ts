/**
 * The version this package deploys: the crate's version, and the package's
 * own. They ship together, so one number says exactly which build a pin gets.
 * CI refuses a build where `Cargo.toml`, `package.json` and this disagree.
 */
export const APP_VERSION = "0.11.0";

export const VERSIONS = {
  metamuse: `ghcr.io/radiosilence/metamuse:v${APP_VERSION}`,
  alpine: "alpine:3.21@sha256:ee16d92f96db08d9d2d07da48555a27f3a69d8f0759021dbc601195ed0d2b5bd",
} as const;
