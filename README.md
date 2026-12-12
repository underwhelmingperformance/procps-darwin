<!--
SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# procps-darwin

procps-ng's `ps`, `top`, `pgrep` and `pkill` for macOS. The project is at an
early stage: see [`PLAN.md`](PLAN.md) for the design and the task list.

## Binary cache

CI publishes the flake's builds to a [cupboard] binary cache. To substitute from
it, add these lines to `nix.conf`:

```text
extra-substituters = https://cupboard.supply/t/procps-darwin
extra-trusted-public-keys = cupboard-procps--darwin-1:Q6yHR4Y3vFvyxpYfzNkEvNfgDcjZQLCt0c1cXy7Diuo=
```

The flake is also on [FlakeHub].

[cupboard]: https://github.com/underwhelmingperformance/cupboard
[FlakeHub]: https://flakehub.com/flake/underwhelmingperformance/procps-darwin
