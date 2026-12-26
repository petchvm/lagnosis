# Lagnosis

Lagnosis is a Windows tool that finds out why your Wi-Fi lags. It measures the
connection for about a minute and then names the most likely cause, which can be
Windows, another program, the router, the Wi-Fi card or the internet connection
itself.

![Lagnosis after a check, showing one burst of lag and "Likely cause: Windows" as the result](docs/lag-check.png)

The lag check exists because of my own laptop. Every 15 seconds, the ping to my
router went from 2 ms to anywhere between 40 and 150 ms, and it stayed that way for
five or six seconds. I turned off every kind of scanning that Windows lets you turn
off, and nothing changed. The cause turned out to be my TP-Link Deco mesh, which kept
making the Wi-Fi card look for other networks. A card cannot hear its own channel
while it does that. Switching off "Mesh Technology" for the laptop in the Deco app
solved it, and Lagnosis automates the measurements that led me there.

## Usage

Download `Lagnosis.exe` from the [releases page](../../releases) and run it. There is
no installer. The file is not signed, so Windows will probably warn you about it
("More info", then "Run anyway"). Smart App Control may block it altogether, and I
would not turn that off just for this.

Pause your downloads and press Start, preferably while the lag is happening. After 65
seconds you have a result:

| Result | What it means |
| --- | --- |
| Windows | Its background scans interrupt the connection. "Fix it" turns them off while Lagnosis is running. |
| A program | Something keeps asking Windows to scan, such as a Wi-Fi analyzer or the network list in the taskbar. |
| Your router | It makes your card scan, which 802.11k allows. Look for a mesh or roaming option in the router's app. |
| Your Wi-Fi card | It scans on its own. Try a newer driver. |
| Router or another device | The lag is regular, but your PC was not scanning. Restart the router, then look for a device that is busy at the same pace. |
| Your internet connection | The Wi-Fi is fine and the lag starts behind the router. |
| Weak signal | The card can barely hear the router. |
| Lag without a pattern | Probably interference or a busy network. The 5 GHz band may help. |

If it finds nothing, run it again once the lag is back. Failing that, I would look at
the game's server or the PC itself.

My own laptop, which runs Windows 11, is the only machine I have tested it on so far.
It should also work on 64-bit Windows 10. If a result looks wrong, please open an
[issue](../../issues) and include the text from "Copy result". It contains the name of
your Wi-Fi card and the measurements, but not your network name or IP address.

## Tweaks

The Settings tab has three options that keep Windows from scanning. They are off by
default and only apply while Lagnosis is running, so quitting restores the Windows
defaults.

- "Disable background scan" is the one "Fix it" turns on.
- "Enable streaming mode" is worth adding if some lag remains.
- "Disable autoconfig" needs administrator rights and stops Windows from listing
  networks at all. I would leave it alone.

None of them made a difference on my laptop, and they will not help you either if the
router or the card is to blame.

Closing the window only hides it in the tray, where you can right-click the icon to
quit. With "Start with Windows", the tweaks are back after every reboot. Settings are
stored under `HKCU\Software\Lagnosis`.

## How it works

For 65 seconds, Lagnosis pings the router 25 times a second, and 1.1.1.1 and 8.8.8.8
five times a second each. A scan shows up as a few seconds of slow replies. Windows
reports the scans it carries out, and the list of nearby networks shows when the card
was listening on other channels. Between the two, it is usually clear who started the
scan.

If both servers slow down together while the router does not, the problem lies behind
the router. The reverse does not count as lag, because my router occasionally skips a
few pings while everything else keeps working.

Windows treats the list of nearby networks as location data and may ask for your
permission. The check also works without it, but then it cannot tell the router and
the card apart. Nothing leaves your PC except the pings.

The analysis is in [src/lag.rs](src/lag.rs) and the measuring in
[src/measure.rs](src/measure.rs). If you also have a Deco and a Realtek card,
[this thread](https://community.tp-link.com/en/home/forum/topic/506350) on TP-Link's
forum is worth reading.

## Building

    cargo build --release
    cargo test
    cargo run --example probe    # applies the tweaks briefly, then reverts them

I use the `stable-x86_64-pc-windows-gnu` toolchain, which does not need Visual Studio.
The only dependency is `windows-sys`.

## Credits

The idea goes back to [WLAN Optimizer](https://www.martin-majowski.de/), which Martin
Majowski released in 2009. Lagnosis was written from scratch and shares no code with
it. Martin Majowski is not involved in this project.

Released under the [MIT license](LICENSE).
