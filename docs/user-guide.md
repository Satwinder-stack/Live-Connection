# Connected user guide

Connected lets you see and control another computer: your own PC from your laptop, or a family member's computer when they need help. Nothing is shared until the person at that computer accepts, and they can see that they're being controlled the whole time.

- [Install](#install)
- [Your device ID](#your-device-id)
- [Same network or over the internet](#same-network-or-over-the-internet)
- [Connecting](#connecting)
- [Accepting a request](#accepting-a-request)
- [The red bar (while you're being controlled)](#the-red-bar-while-youre-being-controlled)
- [The session window (while you're controlling)](#the-session-window-while-youre-controlling)
- [Sending files](#sending-files)
- [Clipboard, sound and multiple screens](#clipboard-sound-and-multiple-screens)
- [Unattended access (Windows)](#unattended-access-windows)
- [On a Mac](#on-a-mac)
- [Updates](#updates)
- [Troubleshooting](#troubleshooting)

## Install

**Windows 10 or 11:** run `Connected_<version>_x64-setup.exe`. It installs for your user only and doesn't need administrator rights.

- **Firewall:** the first time Connected starts, Windows asks whether it may use the network. Allow it on **private** networks.
- **Start with Windows:** Settings → General → **Start with Windows** starts Connected in the system tray when you sign in.
- **Closing the window:** with **Keep running in the system tray** on (the default), closing the window hides Connected; it doesn't quit. To quit, use the tray icon.
- **Uninstalling:** use Windows Settings → Apps. Before uninstalling Connected, remove the service: Settings → Security → Keep available after restarts → **Remove service**. If you forget, the service stays installed but does nothing until Connected is back. Remove it then from an administrator prompt: `"%ProgramFiles%\Connected\Service\connected-service.exe" uninstall`.

**Mac:** see [On a Mac](#on-a-mac). Mac support isn't finished yet.

## Your device ID

Home shows **Your device ID**, nine digits such as `123 456 789`. It belongs to this computer and stays the same.

- Give it to someone who should be able to connect to this computer. **Copy device ID** puts it on the clipboard.
- The ID alone doesn't let anyone in: every request still needs your approval, unless you set up [unattended access](#unattended-access-windows) yourself.

Under the ID, Home says whether this computer is **Ready for connections**. To stop receiving requests altogether, turn off Settings → Connections → **Allow incoming connection requests**. You can still connect to others.

## Same network or over the internet

**Same network** (the same home or office Wi-Fi or cable): nothing to set up. Type the other computer's device ID and Connected finds it.

**Over the internet:** Connected uses **Tailscale**, a free app that links your devices privately. Connected has no servers of its own.

1. Install Tailscale on **both** computers and log in with the **same account**.
2. Home → **Over the internet (Tailscale)** shows whether it's working, and what to do if it isn't (install it, log in, turn it on).
3. Then a device ID works exactly as at home. You can also press **Use** next to a device in that list.

Connected must be running on the other computer either way.

## Connecting

1. On Home, under **Connect to a remote device**, type the other computer's device ID (or its IP address) and press **Connect**.
2. The other computer shows your request. Wait for its user to accept.
3. A session window opens with their screen.

**Save this device** remembers it on the **Devices** page, where you can name it (for example "Office PC") and add it to your favorites. Favorites appear on Home.

If Connected says the other computer's **identity key has changed**, it may have been reinstalled, or another computer may be pretending to be it. Only choose **I trust this device – use its new key** if you know why it changed.

**Active sessions** on Home lists open sessions, with **Show** and **Disconnect**. **Recent connections** lists past ones; **Clear history** empties it.

## Accepting a request

When someone wants to connect, Connected shows **Incoming connection** with:

- the computer's name, **Device ID**, **Address** and **Key** (a fingerprint you can compare out loud if in doubt);
- whether you've connected with it before, or whether it's the first time. A first-time name isn't verified yet: only accept if you know who it is.

Under **Allow them to**, tick what they may do:

| Option | What it allows |
|---|---|
| **See your screen** | Always on: a session means they see your screen |
| **Control the mouse** | Move and click |
| **Use the keyboard** | Type |
| **Share the clipboard** | Copied text, both ways |
| **Hear this computer's sound** | What your speakers play, never your microphone |
| **Send you files** | Saved in `Downloads\Connected`, never opened |

For a new device, or one whose key changed, only seeing the screen is ticked. Then press **Accept** or **Decline**. A request that nobody answers is declined automatically after 60 seconds.

## The red bar (while you're being controlled)

While anyone is connected to your computer, a **red bar** stays at the top of your screen. It shows who is connected, how long for, and whether it's an **Unattended** session.

It has a switch for each permission: **Mouse**, **Keyboard**, **Clipboard**, **Sound** and **Files**. Turn one off and it stops at once. **Disconnect** ends the session.

The person controlling your computer can't click or type into Connected's own windows (the red bar, requests or settings), so they can't give themselves more access.

## The session window (while you're controlling)

The toolbar at the top of the session window has:

- **Mouse**, **Keyboard**, **Clipboard**: what the other person allows. "Mouse off" and similar mean they've turned it off.
- **Screen 1, 2…**: which of their monitors you see (only when they have more than one).
- **System shortcuts**: send Win, Alt+Tab and similar keys to the other computer while this window is focused. Ctrl+Alt+Del and Win+L always stay on your own computer.
- **Ctrl+Alt+Del**: presses it on the other computer, to unlock it or sign in. Only in unattended sessions, and only if the other computer has the Connected service with Ctrl+Alt+Del allowed by its administrator.
- **Mute sound** / **Unmute sound**: the other computer's sound, here.
- **Picture quality**:
  - **Speed**: lower resolution, for slow connections;
  - **Balanced**: the default;
  - **Sharp**: crisper text on fast connections.
- **Send files**.
- **Full screen**.
- Frames per second, bitrate and round-trip time, to show how the connection is doing.

If the network drops briefly, the window says **Reconnecting…**. Connected tries again for up to a minute or so, and continues without a new approval.

## Sending files

1. In the session window, press **Send files** and choose the files.
2. Progress appears under **File transfers**, with a cancel button. On the other computer, the red bar shows **Receiving files**.
3. They are saved on the other computer in **`Downloads\Connected`** (in the user's Downloads folder).

How received files are handled:

- Files are **never opened or run** automatically.
- A file with the same name is **never overwritten**: the new one is saved as `name (1).ext`.
- Each file's checksum is verified. A file that arrived damaged is discarded.
- Received files are marked as **downloaded from another computer**, like files from a web browser. Opening one, Windows may say it "came from another computer" or show a SmartScreen warning, and Office opens documents in Protected View. **That's expected.** Only open files you were expecting.
- While a file is still arriving it ends in `.connected-part`. If the connection drops, sending the same files again continues where it stopped.

Sending files needs the other person's **Send you files** permission. Turning **Files** off in the red bar cancels transfers in progress. Files go one way only: from the controlling computer to the controlled one.

## Clipboard, sound and multiple screens

- **Clipboard:** with **Clipboard** allowed, text you copy on either computer can be pasted on the other. Text only, not files or pictures.
- **Sound:** with **Sound** allowed, you hear what the other computer plays. Its microphone is never sent. Mute it with **Mute sound**.
- **Multiple screens:** the main screen is shown first. Switch with the screen buttons in the toolbar. The red bar follows to the screen being shared.

## Unattended access (Windows)

Unattended access lets you connect to **your own** computers when nobody is there to press Accept, for example your home PC while you're away. It's **off** until you turn it on, and only for devices you trust.

### Setting it up (on the computer you want to reach)

1. **Settings → Security: unattended access.** Enter a **New password (at least 12 characters)**, repeat it, and press **Save password**. Use a password you don't use anywhere else.
2. Turn on **Allow unattended access**.
3. Under **Unattended sessions may**, choose what such sessions may do. They can always see the screen.
4. **Trust a device:** connect from it once in the normal way. When accepting its request, tick **Trust this device for unattended access**. It then appears under **Trusted devices**.

### Connecting unattended (from the trusted device)

On Home, choose **Connect with an unattended access password**, enter the other computer's password, and connect. No one has to accept. **Ask for approval instead** goes back to a normal request.

This only works with a computer you've connected to before with approval, so Connected can recognise it.

### What keeps it safe

- Every unattended session shows the **red bar** and a **Windows notification**. Anyone at the computer can end it with **Disconnect**.
- Wrong passwords are counted. After **5 wrong attempts within 15 minutes** the device and its address are blocked for a while, and attempts from anywhere slow down.
- The password itself is never stored, only a value that can check it.
- If a trusted device's identity key changes (for example after a reinstall), it must be trusted again.

### Taking it back

- **Revoke** next to a device in **Trusted devices** stops it from connecting unattended, and ends any unattended session it has running now.
- Turning off **Allow unattended access**, **Remove password**, or changing the password stops all unattended connections, and ends any running now.
- To end any session, press **Disconnect** in the red bar.

### Keep available after restarts (optional)

On its own, Connected only runs while you're signed in. **Keep available after restarts** installs the **Connected Unattended Access** Windows service, which:

- starts Connected again after a restart or sign-out, with its tray icon and red bar as usual;
- during an unattended session, lets you see and use the **lock screen**, the Ctrl+Alt+Del screen and administrator prompts;
- if an administrator allowed it, lets the session window's **Ctrl+Alt+Del** button work.

Turn on unattended access first, then press **Install service** and approve the administrator prompt. **Remove service** uninstalls it and everything it created. The service is never installed automatically.

Before uninstalling Connected, remove the service: Settings → Security → Keep available after restarts → **Remove service**.

The Windows sign-in screen right after a restart, before anyone has signed in, can't be used remotely.

## Administrator windows (Windows)

Windows doesn't let ordinary apps control windows that run as administrator, such as Device Manager, an administrator command prompt or an installer. While you control a computer, the mouse and keyboard stop working over those windows. Your controller then shows: "This window runs as administrator, so your mouse and keyboard can't reach it. To control it, the other computer's owner turns on "Allow control of administrator windows" (needs the Connected service), or restarts Connected as administrator." The message appears once per window and hides after 15 seconds.

On the computer being controlled, **Settings → Apps that run as administrator** offers two ways around it:

- **Allow control of administrator windows**: the Connected service passes the controller's mouse and keyboard to those apps too, during sessions where you allowed them. It needs administrator approval and installs the Connected service if it isn't there yet; the service then starts with Windows. Windows' own approval prompts (the dimmed "Do you want to allow…" screen) stay out of reach. Turn it off the same way.
- **Restart Connected as administrator**: for this time only. Windows asks for approval. It isn't possible during a session. Afterwards, Settings says "Connected runs as administrator now…".

An administrator can also do it from an elevated prompt: `connected-service elevated-input on` (or `off`).

## On a Mac

**Mac support isn't finished.** Controlling other computers from a Mac, and being controlled on a Mac, are written but haven't been tested on a real Mac yet. Unattended access isn't offered on the Mac.

**First open:** the free Mac download isn't notarized by Apple, so macOS says it "cannot verify" Connected. Click **Done**, open **System Settings → Privacy & Security**, and click **Open Anyway**. You only need to do this once. After an update, you may need to turn Screen Recording and Accessibility off and on again.

**Being controlled:** macOS asks for two permissions, which you give in Connected's **Settings → Being controlled (macOS permissions)**:

- **Allow Screen Recording**, so others can see the screen.
- **Allow Accessibility**, so they can use the mouse and keyboard.

macOS may ask you to restart Connected afterwards. You can change both later in System Settings → Privacy & Security.

**Controlling from a Mac:**

- **Cmd** works as **Ctrl** on a Windows computer, so Cmd+C copies and Cmd+V pastes. The **⌘→Ctrl** button switches Cmd to the Windows key instead.
- To send Cmd+Tab, Cmd+Space and similar keys, macOS needs **Input Monitoring** for Connected. The system shortcuts button asks for it.

Received files go to `Downloads/Connected` in your home folder, marked as downloaded, so macOS checks them before they open.

## Updates

Connected checks for new versions in the background. When one is available, Home and **Settings → Updates** say so.

- It installs **only when you click Install update**.
- It never installs during a session.
- Connected restarts afterwards.
- Every update is checked against Connected's signature before it runs.

**Check for updates** checks right away.

## Troubleshooting

**"Network unavailable" on Home.** Connected couldn't open its network port (UDP 21117). Another copy may be running, or security software may be blocking it. Restart the computer and try again.

**The other computer isn't found by its ID:**
- Make sure Connected is running on it and Home there says **Ready for connections**.
- On different networks, set up [Tailscale](#same-network-or-over-the-internet) on both computers.
- Check the firewall: in Windows Security → Firewall & network protection → **Allow an app through firewall**, make sure Connected is allowed. If you clicked Cancel the first time, allow it there. Over Tailscale, Windows may treat the connection as a **public** network, so allow it there too.
- Connecting by IP address also works.

**The request isn't answered.** The other person has 60 seconds to accept, then it's declined. Ask them to watch for the **Incoming connection** window (Connected comes to the front).

**I can see the screen but can't click or type.** They haven't allowed **Mouse** or **Keyboard**, or turned them off in the red bar. The toolbar shows "Mouse off" or "Keyboard off".

**Unattended access is refused.** Check that:
- the password is right;
- **Allow unattended access** is on at the other computer;
- your device is under its **Trusted devices**.

After several wrong passwords, attempts are blocked for a while. Wait 15 minutes.

**The picture is blurry or slow.** Try **Picture quality → Speed** on a slow connection, or **Sharp** on a fast one. On a weak link, Connected lowers the quality by itself rather than letting the picture fall behind.

**A received file shows a security warning.** That's intentional: files from another computer are marked like downloads. Open it only if you expected it.

**The session keeps saying "Reconnecting…".** The network between the computers dropped. Connected gives up after a minute or so; connect again once the network is back.

**Mac: others see a black screen, or can't control it.** Allow Screen Recording and Accessibility in Settings (see [On a Mac](#on-a-mac)), then restart Connected.

**Where are the logs?** In `%LOCALAPPDATA%\app.connected.desktop\logs\connected.log`. Settings → **About this installation** shows the data folder and the version, which help when reporting a problem.
