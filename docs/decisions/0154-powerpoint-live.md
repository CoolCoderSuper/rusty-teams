---
status: proposed
date: 2027-01-02
superseded-by:
---

# ADR 0154: Microsoft's own script draws a PowerPoint Live deck

## Context

In Teams you share a PowerPoint file instead of your screen ([#1917](https://github.com/danieldaeschle/rusty-teams/issues/1917)). Everybody gets the slides themselves, and a service tells them which slide is on. Until now the app showed a link to such a file, and it could not share one.

Options: draw the slides ourselves, show the file in the PowerPoint web page, or load the script that Teams loads.

## Decision

- **The script of Microsoft draws the slides**, in a web page inside the call window. It comes from the address that Teams web uses, never from the address that somebody else's share names.
- **Sharing:** the share menu lists the PowerPoint files that you opened last. The others see the deck once PowerPoint has made its picture.
- **Watching:** a deck that somebody else shares stands on the stage. The link to the file stays for when the page does not load.
- **The page gets a token for the slide service, and only for it** (`officevoicefrontdoor.officeapps.live.com`). It asks for it when it connects. It gets neither the Teams token nor the one for the files.
- **Whoever shares a deck chooses its links.** The viewer and the picture are only taken from `officeapps.live.com`.
- **The links of a deck open the file without a sign-in**, so they never go to a log.
- Only where the app can show a web page: Windows so far. Elsewhere the link to the file stays. The same holds for a personal account.

Why, and who else does it:

- Teams web does exactly this: same script, same service, same kind of token (read in the scripts of Teams web, 2027-01-02).
- Slides drawn by ourselves would look different from those of the others, and animations and notes would be missing.
- The web page of PowerPoint has no common slide, so everybody would see a different one.

## Consequences

- The script can change at any time, because Teams loads the newest one too. When it fails, the link to the file is still there.
- Left out for now: taking control of somebody else's deck, browsing OneDrive for a file, and a file from this computer.
