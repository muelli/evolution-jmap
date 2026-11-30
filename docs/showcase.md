# Showcase: screenshots and videos for the website

The files in `website/media/` show evolution-jmap in the real Evolution. The
website gallery uses them. The script `ci/showcase/run.sh` makes all of them
again, so a new release can have new pictures with one command.

The data is fictional. The company is "Example Garden Co.". The people have
plant names and addresses at `example.com` and `example.org`. The scenarios
make the contact photos at run time: a round avatar with the initials of the
contact. No photo shows a real person.

## Make the media

1. Build the tree. On a host without the Evolution development packages, let
   the script build it in a container:

   ```console
   $ ci/showcase/run.sh --build
   ```

   On a host with the packages, build as usual (`cmake -S . -B build -G Ninja`
   and `cmake --build build`), then run `ci/showcase/run.sh`.

2. To make only some of the media, name the scenarios:

   ```console
   $ ci/showcase/run.sh snooze calendar
   ```

The script does these steps:

1. It runs each scenario of `ci/showcase/scenarios/` in the container of
   `ci/gui-scenario/run.sh`. The window size is 1280x800 and the theme is the
   default Adwaita theme. The mock server `jmap-mockd` holds the demo data.
2. It runs `ci/showcase/finish.py`. This script makes the PNG files smaller
   with `optipng` and converts each raw recording to WebM (VP9, no sound, at
   most 2 MB, 8 to 20 seconds). It cuts a poster frame from each video. It
   writes `website/media/manifest.json`.

The script needs `podman`, `python3`, `optipng`, `ffmpeg` and `ffprobe` on the
host. The raw output stays in `build/showcase/raw/`. Add `--no-finish` to stop
after the scenarios and keep the raw files only.

## Change the media

`ci/showcase/media.json` lists every output file. For each file it gives the
raw source, the title and the caption. Add an entry there for a new picture.
Keep each caption short, in plain English.

`ci/showcase/showcase.py` has the demo data and the helpers for recordings.
A scenario calls `showcase.setup_demo()` in its setup step, and
`showcase.shot(NAME)` or `showcase.Recorder(NAME)` in its run step.

Look at each new picture before you keep it. Reject a picture with an error
dialog, a password prompt, an empty pane, a cut-off window or a technical
identifier of the mock server.

## Known limits

- The mock server has a fixed clock of 2026-01-01. A message that Send Later
  holds shows that date in the Sent folder. The video of Send Later ends
  before it shows that folder.
- The mock server turns push off when it offers the Snooze extension. The
  video of new mail and the video of Snooze therefore use two separate runs.
- The Snooze run has no shared account. With one, the new Snoozed folder takes
  the selection away from the inbox, and the video would show an empty list.
- The Sieve completion popup shows next to the caret only while the script
  does not scroll. The scenario uses a window that is large enough.
- Evolution crashes now and then at startup. `ci/showcase/run.sh` tries a
  failed scenario up to three times.
