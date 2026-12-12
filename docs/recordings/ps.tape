# SPDX-FileCopyrightText: 2026 Iain Lane <iain@orangesquash.org.uk>
#
# SPDX-License-Identifier: GPL-3.0-or-later

# From the repository root on macOS, run `nix develop -c just record-ps`.
# Recording needs Python 3, VHS (tested with 0.12.1), FFmpeg and Chrome.
# The recipe builds ps-ng and starts three test children in a new session.
# It passes their session ID as $sid to a separate shell. Sorting by distinct
# thread counts and omitting IDs keeps the transcript stable across runs.
# Check ps.gif after rendering: frame timing and font rendering can vary.
Output ps.gif
Output ps.ascii
Require ps-ng

Set Shell "bash"
Set FontFamily "Menlo"
Set FontSize 26
Set Width 960
Set Height 256
Set Padding 28
Set Framerate 20
Set TypingSpeed 55ms

Hide
Sleep 500ms
Type `PS1='$ '; clear`
Enter
Sleep 500ms
Show

Type `ps-ng -s "$sid" --sort=-nlwp -o nlwp=THREADS,args`
Sleep 400ms
Enter
Sleep 4s
