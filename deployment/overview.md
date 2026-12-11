Formats [Dockerfiles](https://docs.docker.com/engine/reference/builder), and Containerfiles, which Podman and Buildah use.

## Install and setup

In your project's directory with a dprint.json file, run:

```shellsession
dprint add dockerfile
```

This will update your config file to have an entry for the plugin. Then optionally specify a `"dockerfile"` property to add configuration:

```jsonc
{
  "dockerfile": {
    // dockerfile config goes here
  },
  "plugins": [
    "npm:@dprint/dockerfile@x.x.x"
  ]
}
```

## Matched files

By default, the plugin formats files named `Dockerfile` or `Containerfile`, and files with a `.dockerfile`, `.Dockerfile`, `.containerfile` or `.Containerfile` extension (ex. `app.Dockerfile`).

To also format files like `Dockerfile.dev` or `Containerfile.prod`, add an association, which `dprint init` adds for you:

```json
{
  "dockerfile": {
    "associations": ["**/Dockerfile.*", "**/Containerfile.*"]
  }
}
```
