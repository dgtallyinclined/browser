# Browser

A small, quiet web browser for Windows. Free, no account, no ads.

It runs on the WebView2 engine that is already part of Windows 10 and 11, so the app itself is only a few megabytes and tabs you are not using go to sleep.

![Browser, light theme](docs/screenshot-light.png)

## Download and install

1. Go to the [latest release](../../releases/latest).
2. Under **Assets**, click the file whose name ends in **x64-setup.exe**. Your browser downloads it.
3. Open the downloaded file (double-click it in your Downloads folder).
4. Windows may show a blue box saying **"Windows protected your PC"**. This appears for apps from small makers that have not bought a code-signing certificate; it is not a virus warning. Click **More info**, then **Run anyway**.
5. Browser installs for your Windows account only (no administrator password needed) and opens. It also adds itself to the Start menu.

To update: when a newer version is out, a link appears at the bottom right of Browser. Click it, download the new setup file and run it. Your bookmarks and settings stay.

To uninstall: Windows **Settings** > **Apps** > **Installed apps** > **Browser** > **Uninstall**.

Needs Windows 10 or 11, 64-bit. WebView2 is already on every up-to-date Windows 10 and 11 PC.

## Formerly Lean Browser

Browser was called Lean Browser up to version 1.10. Version 2.0 is the same app with the new name. Install it over the top: your bookmarks, groups, settings and website sign-ins carry straight over. Then remove the old "Lean Browser" entry from Windows **Settings** > **Apps** > **Installed apps**, leaving **"Delete the application data"** unticked (Browser uses that data).

## What it does

- **Tab groups.** Colour-coded groups such as Work and Personal. Click a group to fold it; double-click or right-click to rename.
- **Bookmarks as icons** on the start page, with folders and a search box. Import from Chrome in one click, or from a bookmarks file exported by any browser.
- **Ads and trackers blocked.** Common ad slots, cookie banners and sign-up pop-ups are hidden.
- **Sleeping tabs.** Tabs you have not looked at for a few minutes use no memory and wake when clicked. Tabs playing sound never sleep, and you can right-click any tab and choose **Keep this tab running in the background** so it never sleeps or reloads.
- **Book reader.** Opens EPUB books in its own reader (chapters, arrow-key page turning, width and text size, remembers your page) and PDFs in the built-in viewer. Can open PDFs and EPUBs from File Explorer.
- **Downloads with a progress bar.** The file name, percent, speed and time left show at the bottom of the window, with Cancel. The download button at the top opens a short list of recent downloads with **Open** and **Show in folder**.
- **Light and dark**, or follow Windows.
- **Zoom per site**, search engine of your choice (Google by default), and an option to show websites in Times New Roman.
- **Saves passwords and form details** if you allow it, encrypted with your Windows account (the same way Edge does).
- Can be your default browser (Settings > **Make Browser my default browser**).

![Browser, dark theme with bookmark folders](docs/screenshot-dark.png)

## Privacy

- Browser has no account and sends nothing about you to its maker.
- Once a day it asks GitHub whether a newer version exists. Nothing else is sent.
- Bookmark icons are fetched from DuckDuckGo's icon service.
- Your bookmarks, groups and settings stay on your PC in `%APPDATA%\uk.kushilov.leanbrowser`. Website data (sign-ins, cookies) is stored next to it.

## Optional extras (off by default)

- **Bookmark sync** with Chrome, Edge and Brave (Settings > Bookmark sync). This needs the separate Bookmarks Merger tool and Python on your PC. If you do not have them, leave this switched off; everything else works without it.
- **Let Claude use a tab.** For people who use Claude on their PC: it lets Claude drive one tab while you work in the others. While it is on, any program on your PC can control that tab through `127.0.0.1:9222`, so switch it off when you do not need it.

## Problems and ideas

Use the **Issues** tab at the top of this page to report a problem or suggest a feature.

## Also by the maker

**[Manager](https://github.com/dgtallyinclined/manager)** (formerly System Sentry) – battery levels for your mouse, keyboard and headphones, and PC clean-up, in the Windows 11 tray.

## Licence

Free to use, share and change under the [MIT licence](LICENSE). Third-party parts are listed in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
