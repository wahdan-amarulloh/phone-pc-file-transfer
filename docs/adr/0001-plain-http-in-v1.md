---
status: accepted
---
# Plain HTTP in v1

The Host serves plain HTTP in v1, because a self-signed certificate shows a browser warning to every new Web Client Device and the Host is meant for trusted home networks. A UI notice says so, and HTTPS can be revisited later.

## Considered Options

- **Self-signed HTTPS:** rejected for v1 because every new browser has to click through a warning, and some web APIs misbehave until it does.

## Consequences

- The password and file contents can be read by anyone sniffing the same Wi-Fi.
- The Companion App must opt into cleartext traffic in its Android configuration (Android 9+ blocks it by default). This gets awkward if the app is ever published on Google Play.
- Moving to HTTPS later changes the URLs in QR codes and the Host addresses stored by the Companion App.
