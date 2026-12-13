<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# The helper daemon

macOS lets a user other than root read the pids, user and group IDs, terminal,
command name, scheduling data and start time of other users' processes. It
withholds their CPU times, memory sizes, threads, arguments, environment,
working directory and open files.

`procps-helperd` runs as root, reads process data for the tools, and applies the
access rules of Linux's `/proc` without `hidepid` before it returns the data.
Every user can then read another user's command line, CPU times, memory sizes
and number of open files. The environment, working directory, descriptor list,
memory regions and private resident size (`USS`) are restricted to root and
callers whose effective user and group IDs match all the target's real,
effective and saved IDs while `P_SUGID` is clear. The kernel can still withhold
values. The helper never sends signals. `pkill` rechecks each target's start
time locally and signals as the invoking user.

## Choosing a source

The tools choose a source when they need a snapshot. `PROCPS_DARWIN_SOURCE`
controls that choice:

- Unset or empty: an effective user ID of 0 means local reads. Other users try
  the helper if `/var/run/procps-helperd.sock` exists at source selection, and
  otherwise read locally for the whole invocation.
- `local`: always read locally, even with the helper installed.
- `helper`: require the helper, even as root. Report errors without falling back
  to local reads. This does not override access restrictions.
- Any other value is an error.

In automatic mode a failed helper request makes the tool read that snapshot
locally. A missing socket, failed socket or peer identity check, or protocol
version mismatch makes it use local reads for the rest of that invocation. A
field denied in a successful reply is not a failed request. Local reads can
leave gaps in `top` and change what `pgrep -f` or `pkill -f` matches. See
[Darwin mappings][fallback].

After a temporary failure such as a refused connection, busy helper or timeout,
the next snapshot tries the helper again, except in interactive `top`. There,
the client allows one second for connection, request and reply together.
Automatic retries wait 1, 2, 4, 8, 16 and then 30 seconds after successive
failures. A success resets the delay. Forced helper mode reports the first
error.

Local collection has no deadline, including after a helper failure. A worker
reads the process table, so the terminal still responds to input while a
snapshot is in progress.

[fallback]: mappings.md

Fallback normally produces no diagnostic. To check the helper from a build of
this project, run:

```sh
PROCPS_DARWIN_SOURCE=helper PROCPS_DARWIN_LOG=debug target/release/ps -p "$$" -o pid,comm
```

`PROCPS_DARWIN_LOG` takes a `tracing` filter directive. The tool logs to
standard error, as readable text on a terminal and JSON otherwise. Leave it
unset for ordinary use. This setting on the client does not change the daemon's
log level.

## Activation and upgrades

launchd starts the helper when a tool connects to
`/var/run/procps-helperd.sock`. The helper exits 60 seconds after it starts or
after its last connection closes, whichever is later, but not while a snapshot
is running. After it has run for an hour, it also exits when a tool connects
while it has no open connection and no running snapshot, or within a second once
it has neither. launchd then starts a new helper for the next connection.

The helper logs JSON to `/var/log/procps-helperd.log`, and newsyslog rotates the
log. An administrator can turn on the `debug` level, at which the log records
every request with the client's user. Errors during a connection also record the
client's user at the default level. Because the log records users, only root and
members of the `admin` group can read it.

[`helper-security.md`][security] describes what the helper defends against.

[security]: helper-security.md

Upgrade the tools and helper together. Protocol version 9 adds requests for
memory totals and descriptor counts without the corresponding lists. Clients and
helpers do not negotiate versions. If the versions differ, update the launchd
job to run the matching binary and restart any long-running clients that have
switched to local reads. With nix-darwin, update the flake input and rebuild.
For a standalone upgrade, unload the job as for removal, replace the binary and
configuration, and load the job again. Keep the existing log. Check with
`PROCPS_DARWIN_SOURCE=helper`.

Installing the helper is optional and independent of the choice of
[command names](compatibility.md#choosing-command-names). Both layouts include
`procps-helperd`. Installing the tools alone does not enable a launchd job.

## Installing with nix-darwin

If the helper is installed without nix-darwin, remove that installation first,
as [described below][removing]. nix-darwin stops with an error when it finds the
newsyslog rule in `/etc` that it did not install.

[removing]: #removing-an-installation-without-nix-darwin

Add this repository's flake as an input, import its module and enable the
helper. The flake uses nix-darwin in its checks, so make its `nix-darwin` input
follow yours:

```nix
{
  inputs = {
    nix-darwin.url = "github:nix-darwin/nix-darwin";

    procps-darwin = {
      url = "github:underwhelmingperformance/procps-darwin";
      inputs.nix-darwin.follows = "nix-darwin";
    };
  };

  outputs = {nix-darwin, procps-darwin, ...}: {
    darwinConfigurations.example = nix-darwin.lib.darwinSystem {
      modules = [
        procps-darwin.darwinModules.default
        {
          nixpkgs.hostPlatform = "aarch64-darwin";
          services.procps-helperd.enable = true;
          system.stateVersion = 6;
        }
      ];
    };
  };
}
```

`darwin-rebuild switch` then installs the launchd job and the newsyslog rule.
Set `services.procps-helperd.enable = false` to remove them. nix-darwin leaves
the log files. To delete them, run `sudo rm -f /var/log/procps-helperd.log*`.

## Installing without nix-darwin

Build the helper, then install the binary, the log, the launchd job and the
newsyslog rule as root, and load the job:

```sh
cargo build --release --locked -p procps-helperd

sudo install -d -o root -g wheel -m 755 /usr/local/libexec
sudo install -o root -g wheel -m 755 target/release/procps-helperd \
  /usr/local/libexec/procps-helperd
sudo install -o root -g admin -m 640 /dev/null /var/log/procps-helperd.log
sudo install -o root -g wheel -m 644 \
  packaging/launchd/io.github.underwhelmingperformance.procps-helperd.plist \
  /Library/LaunchDaemons/
sudo install -o root -g wheel -m 644 packaging/newsyslog/procps-helperd.conf \
  /etc/newsyslog.d/
sudo launchctl bootstrap system \
  /Library/LaunchDaemons/io.github.underwhelmingperformance.procps-helperd.plist
```

The job runs the binary from `/usr/local/libexec/procps-helperd`. To install the
binary elsewhere, change the path in the property list too.

## Removing an installation without nix-darwin

Unload the job, then delete the files that the installation created:

```sh
sudo launchctl bootout system/io.github.underwhelmingperformance.procps-helperd
sudo rm -f \
  /Library/LaunchDaemons/io.github.underwhelmingperformance.procps-helperd.plist \
  /etc/newsyslog.d/procps-helperd.conf \
  /usr/local/libexec/procps-helperd \
  /var/run/procps-helperd.sock \
  /var/log/procps-helperd.log*
```
