# Parachute brand

Parachute is an open-source take on voice computer use: you say what you need and it works your Mac for you. The name follows the skydiving idea. A parachute is what lets you let go safely, and you can take the controls back at any moment.

## The mark

`mark.svg` is a ram-air canopy with the pointer hanging beneath it as the jumper. It is drawn in `currentColor` on a 64-unit grid, so it takes the colour of whatever it sits in. It reads down to 16 px. The menu bar uses it as a template image (`menubar.png`, 36 px for 18 pt).

Keep the pointer below the canopy, and keep the suspension lines; without them the mark reads as a cursor and a dome rather than one figure.

## The app icon

`icon-1024.png` is the master icon on Apple's 1024 grid: an 824 pt pearl squircle with a soft shadow. The canopy is frosted glass, warm canopy yellow at its crown fading to sky blue at the edges, and the pointer is glossy navy. `Parachute.icns` is built from it, and `icon-512.png` is the copy shown in setup.

`source/icon-render.png` is the original render, made with Higgsfield (Nano Banana) from the mark. To rebuild the icon from a new render, cut the squircle out with a superellipse mask (n = 5), place it at 100 pt inset on a 1024 canvas, and run `iconutil` on the standard sizes.

## Colour

| Name | Hex | Use |
|---|---|---|
| Canopy | `#FFC23D` | Everything the agent does: its cursor, highlights, the task in progress, its voice in the meter. |
| Sky | `#6EC6FF` | Everything the user does: their voice, focus rings, links. |
| Navy | `#1D2130` | The pointer in the mark; text on canopy. |
| Pearl | `#F4F6FA` | The icon's body; the mark on dark surfaces. |
| Level 0 | `#1E1C1C` | Window backgrounds. |
| Level 1 | `#272424` | Panels and cards. |
| Level 2 | `#353131` | Controls on cards. |
| Level 3 | `#453F3F` | Hover and selected states. |

The notch is pure black, so it meets the hardware notch without a seam.

Sky and canopy are the two voices of a conversation, and the interface keeps them apart: sky is never used for the agent, and canopy never for the user. The thermal, a column of rising air drawn by a shader, shifts between the two to show who is talking.

## Type

The interface uses the system's own faces: SF Pro Rounded (`ui-rounded`) for headings and SF Pro (`system-ui`) for everything else, Regular for reading and Medium for labels and buttons. Nothing is bundled, so nothing needs a licence.

## Voice

Plain, short, sentence case. Say what happened or what to do next, in the user's terms: "Clicked Send", "Needs your answer", "Allowed Screen Recording already? Reopen Parachute to finish." Errors say what went wrong and where to fix it, and never apologise.

## Using the name and logo

The code is MIT licensed, but the Parachute name, the mark and the app icon are not covered by that license. They identify this project. You're welcome to fork Parachute and ship your own version, but give it a different name and icon, so nobody mistakes it for this one. Saying that your app is based on Parachute, with a link here, is fine.
