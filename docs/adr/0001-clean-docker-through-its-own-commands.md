# Clean Docker only through its own commands

Docker on a Mac keeps images, containers, build cache and volumes together in one disk image. Deleting that file is simpler and frees more space, but it destroys every volume, including any databases. kspace therefore cleans Docker only by running Docker's own commands and never deletes Docker's files directly.

## Consequences

When Docker isn't running, kspace can show how much disk space it uses but can't clean it.
