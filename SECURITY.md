# Security

Parachute operates your Mac, so security problems matter. Please report a vulnerability privately: on GitHub, open the repository's **Security** tab and choose **Report a vulnerability**. Don't open a public issue for it.

Useful to include: what an attacker can make Parachute do, the steps to reproduce it, and your macOS version and the models chosen in Settings.

## What is in scope

- Text on screen, in a web page or in an email getting Parachute to act on it as an instruction.
- Getting past the safety checks: the countdown before final actions, the refusal to type into password fields, or the refusal to open links that aren't web addresses.
- Your API key, audio, video or screenshots reaching anywhere other than OpenAI.
- Anything Parachute typed showing in the notch panel, which is visible during screen shares.

Parachute keeps your key in the login Keychain and sends it only to `api.openai.com`. The assistant's requests are sent with storage turned off.
