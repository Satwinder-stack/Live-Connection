# Changelog

All notable changes to Connected are listed here.

## Unreleased: 0.1.0

The first version of Connected: see and control your other computers, with permission, over your own network or the internet. There are no Connected servers and no account.

How to use it: [docs/user-guide.md](docs/user-guide.md).

### The basics

- Each computer gets a permanent 9-digit **device ID**, shown on Home, plus its own identity key.
- **Devices** page: save the computers you connect to, give them names, and mark favorites (favorites also show on Home).
- **Recent connections** on Home: who connected, in which direction, when, and for how long. It never records what was on screen or typed.
- Starts with Windows if you want, and keeps running in the system tray.

### Remote sessions on your network

- Connect by device ID or IP address. A device ID is found automatically on your local network.
- **Nothing is shared until the other person accepts.** The request shows the computer's name, ID, address and key, and is declined automatically after 60 seconds.
- **Warns you when a computer's identity changes**, for example after Connected was reinstalled on it. Control is then off by default.
- The other person chooses what you may do (see the screen, use the mouse, use the keyboard), and can change it at any time.
- A **red bar** stays at the top of the controlled computer's screen for as long as anyone is connected, with a Disconnect button.
- Remote clicks and keys can never operate Connected itself on the other computer (its red bar, requests or settings).

### Over the internet

- Works over the internet through **Tailscale** (free), installed and logged in on both computers. Home shows Tailscale's status and what to do next.
- A device ID is also found among your Tailscale devices, so it works the same as at home.

### Session features

- **Multiple monitors:** pick which of the other computer's screens to see.
- **Clipboard:** copied text is shared both ways.
- **Sound:** hear what the other computer is playing (never its microphone). You can mute it.
- **System shortcuts:** Win, Alt+Tab and similar keys can go to the other computer while its window is focused.
- **Send files** to the other computer. They are saved in `Downloads\Connected` and never opened automatically.
- **Picture quality:** Speed, Balanced or Sharp.
- **Automatic reconnection** when the network drops for a moment.
- Uses your graphics hardware for video when it can (Intel, NVIDIA or AMD).
- Each of these needs the other person's permission, and they can turn each one off from the red bar.

### Unattended access (Windows)

- Connect to your own computers when nobody is there to press Accept. **Off by default.**
- Needs a password you set (at least 12 characters), and only works from devices you trusted while accepting one of their requests.
- Repeated wrong passwords block the device and its address for a while.
- Every unattended session still shows the red bar and a Windows notification.
- You choose in advance what unattended sessions may do.
- You can revoke a trusted device at any time.
- Optional **Connected Unattended Access** Windows service, installed with administrator approval. It keeps Connected available after a restart or sign-out, and lets you work at the lock screen and press Ctrl+Alt+Del during a session.
- **Control of administrator windows** (Device Manager, admin command prompts, installers), off by default. An administrator turns it on, and the Connected service then passes the remote mouse and keyboard to those windows during sessions that allow input. Windows' own approval prompts stay out of reach outside unattended sessions.

### Reliability, security and updates

- Video stays live on slow or unreliable connections instead of falling seconds behind.
- **Updates:** Connected checks for new versions, but only installs one when you click Install, and never during a session. Every update is signature-checked before it runs.
- Received files are marked as **downloaded from another computer**, so Windows (and macOS) show their usual warnings before you open or run them.
- Partly received files can only be resumed by the computer that sent them.

### macOS

Work in progress:

- **Controlling other computers from a Mac:** written, but not yet tested on a real Mac.
- **Being controlled on a Mac:** written, but not yet tested on a real Mac. It needs Screen Recording and Accessibility, which you allow in Settings.
- **Unattended access** isn't offered on the Mac yet.
