# Use a one-job helper for sudo

Some items can only be scanned or deleted with administrator access. Running all of kspace as root would be simpler, but any bug could then damage the whole Mac. kspace therefore always runs as the normal user, and `sudo` starts a small helper that does one job and exits.

## Consequences

The helper doesn't trust the request it receives. It repeats the Protected, identity and symbolic link checks itself, so those checks deliberately run twice.
