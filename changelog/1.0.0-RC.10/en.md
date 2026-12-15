Tenth release candidate of Vixeeny 1.0. Please report anything that goes wrong: Settings → About → Report a problem.

## Updates

- Update checks skip the extra `latest.json` redirect when GitHub's API already carries the release signatures and localized notes, cutting check latency from several seconds to under half a second.
- Update verification and extraction use 256 KiB read buffers and flush extracted files to disk concurrently instead of serially.
- Added an indeterminate progress bar while checking for updates or waiting for the first download bytes so activity is visible immediately.

## Fixes

- Changelog: snapped scroll offsets and note line heights to integer pixels so release notes no longer wobble vertically during smooth scrolling in Settings and What's New.
