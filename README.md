<div align="center">

<img src="docs/icon.png" alt="A Wi-Fi symbol whose right half comes too late" width="112">

# Lagnosis

Finds out why your Wi-Fi lags, and tells you what to try next.

<a href="https://github.com/petchvm/lagnosis/releases/latest/download/Lagnosis.exe"><img src="docs/download.png" alt="Download for Windows" height="56"></a><br>
<sub>64-bit Windows 10 or 11, under 1 MB, no installer</sub>

<img src="docs/demo.webp" alt="A check with simulated lag, sped up: Windows is the problem, Fix it stops its scans, and the second check comes out good. In dark mode." width="360">

<img src="docs/start.png" alt="Before a check, with a single button. In light mode." width="30%">&nbsp;&nbsp;
<img src="docs/result.png" alt="The result: Windows is the problem, with a next step and a graph each for Wi-Fi and internet. In dark mode." width="30%">&nbsp;&nbsp;
<img src="docs/fixed.png" alt="The check after the fix: Your connection is good, and that lag is gone. In the Gruvbox light theme." width="30%">

</div>

Lagnosis measures the connection for one to five minutes and names the most likely
cause. That can be Windows, another program, the router, the Wi-Fi card or the internet
connection itself.

> [!NOTE]
> The file is not signed, so Windows will probably warn you about it ("More info", then
> "Run anyway"). Smart App Control may block it altogether, and turning that off just
> for this is not worth it. Lagnosis has been tested on Windows 11. It should run on
> Windows 10 too, but nobody has confirmed that yet.

## Usage

Pause your downloads and press "Start check", preferably while the lag is happening.
Bad lag that is always there shows within a minute. If it comes and goes, the check
takes up to five, and on good Wi-Fi about three. You can hide the window meanwhile.
Then you get a rating each for your Wi-Fi and your internet, a next step and one of
these results:

| Result | What it means |
| --- | --- |
| Windows | Its background scans interrupt the connection. "Fix it" turns them off while Lagnosis is running. |
| A program | Something keeps asking Windows to scan, such as a Wi-Fi analyzer or the network list in the taskbar. |
| Your router | It makes your card scan, which 802.11k allows. Look for a mesh or roaming option in the router's app, such as [Mesh Technology](https://community.tp-link.com/en/home/forum/topic/506350) on a TP-Link Deco. |
| Your Wi-Fi card | It scans on its own. Try a newer driver. |
| Your Wi-Fi | The signal is weak, the channel is crowded, the card saves power or it uses the 2.4 GHz band. If none of that fits, the result says so. |
| Something in your network | The lag is regular, but your PC was not scanning. Restart the router, then look for a device that is busy at the same pace. |
| This PC | It downloaded or uploaded a lot during the check, which can cause lag by itself. |
| Your internet | The lag starts behind the router. |

If nothing is wrong, it says "Your connection is good". That can include a few short
freezes, since up to one a minute is normal on Wi-Fi. Run it again once the lag is back.
If there is still nothing, look at the game's server or the PC itself.

Once you have tried the next step, press "Check again". The new result is compared with
the one before and only called better or worse if the difference is larger than the
usual ups and downs. If nothing has changed, you get something else to try.

If a result looks wrong, open an [issue](../../issues) and include the text from "Copy
result". It contains the measurements with the time and length of every freeze, the
name, driver and a few settings of your Wi-Fi card, and whether a VPN was in use. Your
network name and IP address are not in it.

## Settings

Three tweaks keep Windows from scanning. They are off by default and only apply while
Lagnosis is running, so quitting restores the Windows defaults.

- "Stop background scans" is the one "Fix it" turns on.
- "Streaming mode" is worth adding if some lag remains.
- "Stop autoconfig" stops Windows from listing networks at all and needs administrator
  rights. To get them, right-click the file and pick "Run as administrator". Best left
  off.

Closing the window only hides it next to the clock. To quit, right-click the icon there
or use the button on the About page. With "Start with Windows", the tweaks are back
after every reboot.

Lagnosis follows the light or dark mode of Windows. You can also pick one yourself, or
Gruvbox in light or dark. Everything is stored under `HKCU\Software\Lagnosis`.

## How it works

Lagnosis pings the router 25 times a second, about as often as a game talks to its
server, and 1.1.1.1 and 8.8.8.8 five times a second each. On healthy Wi-Fi the router
answers within 2 to 5 ms, and from 25 ms on a reply counts as late. One from the
internet is late if it takes 30 ms longer than the quick ones, or more than 100 ms.
From 2% late or 1% lost the rating is "Fair", and from 5% or 2% it is "Poor". An odd
freeze weighs a little less than lag that is always there.

Freezes are counted as well. In a freeze, nothing gets through for at least 0.3 seconds
within a second. More than one a minute is "Fair" and more than three are "Poor". They
come at random, so a short check would say something else each time. That is why
Lagnosis goes on until more pings are unlikely to change the rating, for five minutes
at most.

A Wi-Fi card cannot hear its own channel while it looks for other networks, so a scan
shows up as a few seconds of slow replies. Windows reports the scans it carries out,
and the list of nearby networks shows when the card was listening on other channels.
Between the two, it is usually clear who started the scan. A single hit can be a
coincidence, so a scan only gets the blame if the lag keeps coming with it. If there was
none, the signal strength, the load on the channel, the power plan and the PC's own
traffic are next.

Pings to the internet have to cross the Wi-Fi first. What is slow at both ends is the
Wi-Fi, and what is slow only beyond the router is the internet. The reverse does not
count as lag, because some routers answer pings last while everything else keeps
working.

With a VPN on, the pings to the internet go through it, just like a game's packets. If
the lag starts behind the router, the first step is to check again without the VPN. If
the VPN or a firewall seems to block the pings, the result says so.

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

The Gruvbox themes use the colours of [Gruvbox](https://github.com/morhetz/gruvbox) by
morhetz, in the [base16 version](https://github.com/dawikur/base16-gruvbox-scheme) by
Dawid Kurek ([license](licenses/gruvbox.txt)).

Released under the [MIT license](LICENSE).
