# dprint-plugin-dockerfile

[![](https://img.shields.io/crates/v/dprint-plugin-dockerfile.svg)](https://crates.io/crates/dprint-plugin-dockerfile) [![npm version](https://img.shields.io/npm/v/@dprint/dockerfile.svg)](https://www.npmjs.com/package/@dprint/dockerfile) [![CI](https://github.com/dprint/dprint-plugin-dockerfile/workflows/CI/badge.svg)](https://github.com/dprint/dprint-plugin-dockerfile/actions?query=workflow%3ACI)

Dockerfile code formatter plugin for [dprint](https://dprint.dev).

## Install

[Install](https://dprint.dev/install/) and [setup](https://dprint.dev/setup/) dprint.

Then in your project's directory with a dprint.json file, run:

```shellsession
dprint add dockerfile
```

See https://dprint.dev/plugins/dockerfile/ for more information.

## Matched files

By default, this plugin formats files named `Dockerfile` or `Containerfile` (Podman and Buildah), and files with a `.dockerfile`, `.Dockerfile`, `.containerfile` or `.Containerfile` extension (ex. `app.Dockerfile`).

To also format files like `Dockerfile.dev` or `Containerfile.prod`, add an association to your dprint.json. Associations are added to the default matches, so they don't need to be repeated:

```jsonc
{
  "dockerfile": {
    "associations": ["**/Dockerfile.*", "**/Containerfile.*"]
  }
}
```
