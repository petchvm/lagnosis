# Lagnosis

Windows tool that finds out why your Wi-Fi lags. It measures the connection for a
minute and then names the most likely cause, which can be Windows, another program,
the router, the Wi-Fi card or the internet connection itself.

![Lagnosis after a check, showing one burst of lag and "Likely cause: Windows" as the result](docs/lag-check.png)

## Usage

Download `Lagnosis.exe` from the [releases page](../../releases) and run it. There is
no installer. It needs 64-bit Windows 10 or 11 and has only been tested on 11 so far.

The file is not signed, so Windows will probably warn you about it ("More info", then
"Run anyway"). Smart App Control may block it altogether, and turning that off just
for this is not worth it.

Pause your downloads and press Start, preferably while the lag is happening. After 65
seconds you have a result:

| Result | What it means |
| --- | --- |
| Windows | Its background scans interrupt the connection. "Fix it" turns them off while Lagnosis is running. |
| A program | Something keeps asking Windows to scan, such as a Wi-Fi analyzer or the network list in the taskbar. |
| Your router | It makes your card scan, which 802.11k allows. Look for a mesh or roaming option in the router's app, such as [Mesh Technology](https://community.tp-link.com/en/home/forum/topic/506350) on a TP-Link Deco. |
| Your Wi-Fi card | It scans on its own. Try a newer driver. |
| Router or another device | The lag is regular, but your PC was not scanning. Restart the router, then look for a device that is busy at the same pace. |
| Your internet connection | The Wi-Fi is fine and the lag starts behind the router. |
| Weak signal | The card can barely hear the router. |
| Lag without a pattern | Probably interference or a busy network. The 5 GHz band may help. |

If it finds nothing, run it again once the lag is back. If there is still nothing, look
at the game's server or the PC itself.

If a result looks wrong, open an [issue](../../issues) and include the text from "Copy
result". It contains the name of your Wi-Fi card and the measurements, but not your
network name or IP address.

## Tweaks

The Settings tab has three options that keep Windows from scanning. They are off by
default and only apply while Lagnosis is running, so quitting restores the Windows
defaults.

- "Disable background scan" is the one "Fix it" turns on.
- "Enable streaming mode" is worth adding if some lag remains.
- "Disable autoconfig" needs administrator rights and stops Windows from listing
  networks at all. Best left off.

Closing the window only hides it in the tray, where you can right-click the icon to
quit. With "Start with Windows", the tweaks are back after every reboot. Settings are
stored under `HKCU\Software\Lagnosis`.

## How it works

For 65 seconds, Lagnosis pings the router 25 times a second, and 1.1.1.1 and 8.8.8.8
five times a second each. A Wi-Fi card cannot hear its own channel while it looks for
other networks, so a scan shows up as a few seconds of slow replies. Windows reports
the scans it carries out, and the list of nearby networks shows when the card was
listening on other channels. Between the two, it is usually clear who started the scan.

If both servers slow down together while the router does not, the problem lies behind
the router. The reverse does not count as lag, because some routers skip a few pings
now and then while everything else keeps working.

Windows treats the list of nearby networks as location data and may ask for your
permission. The check also works without it, but then it cannot tell the router and
the card apart. Nothing leaves your PC except the pings.

The analysis is in [src/lag.rs](src/lag.rs) and the measuring in
[src/measure.rs](src/measure.rs).

## Building

    cargo build --release
    cargo test
    cargo run --example probe    # applies the tweaks briefly, then reverts them

The `stable-x86_64-pc-windows-gnu` toolchain works without Visual Studio. The only
dependency is `windows-sys`.

## Credits

The idea goes back to [WLAN Optimizer](https://www.martin-majowski.de/), which Martin
Majowski released in 2009. Lagnosis was written from scratch, shares no code with it
and is not affiliated with its author.

Released under the [MIT license](LICENSE).
