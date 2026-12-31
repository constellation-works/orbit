# Dashboard theme

Contents:

- [Find the control](#find-the-control)
- [Which control you have](#which-control-you-have)
- [Choose a theme](#choose-a-theme)
- [Saved choice](#saved-choice)
- [System](#system)
- [Verify](#verify)

The **Theme** control switches the dashboard between light and dark. Its form
depends on the build:

- **Toggle** (builds that include the one-button change): one icon button in the
  top bar, beside **Notify**. Where the dashboard is dark, a sun shows and a
  press switches to Light; where it is light, a moon shows and a press switches
  to Dark. Its name says the switch: **Switch to light theme** or **Switch to
  dark theme**. It has no tooltip.
- **Icon control** (v0.58.0 to v0.64.0, and development builds that include the
  icon-choices change): three icon buttons.
  - **Dark** (moon): the dark palette.
  - **Light** (sun): the light palette.
  - **System** (monitor): light or dark, following the operating system's
    appearance as the browser reports it. It follows a change to that setting
    while the tab is open.
- **Dropdown** (v0.56.0, v0.57.0, and development builds before the icon-choices
  change): a box showing the current choice, **Dark**, **Light** or **System**,
  whose accessible name is **Theme**, with no icons.

The choice belongs to one browser. Nothing on the host stores or configures it:
no `orbit config` key or server setting holds it. Theme selection appears in
Orbit 0.56.0 and later; an older dashboard has no **Theme** control.

## Find the control

- On the toggle, find the icon button in the top bar beside **Notify**. It has
  no visible label; its name starts with **Switch to**.
- On the icon control, find **Theme** in the top bar on screens wider than 760
  pixels.
- On the toggle and the icon control, at 760 pixels or narrower the control moves
  out of the top bar into the footer of the **More** dialog: choose **More** in
  the bottom navigation, then look in that dialog's footer for **Theme**.
- On the dropdown, find **Theme** in the top bar at every width.
- Builds older than v0.56.0 have no **Theme** control.

## Which control you have

To confirm in the browser's developer console, run
`document.getElementById("dashboard-theme").tagName`: it prints `"BUTTON"` for
the toggle, `"DIV"` for the icon control and `"SELECT"` for the dropdown.

## Choose a theme

1. Open the dashboard. See [Dashboard](remote-access-dashboard.md#dashboard).
2. Find **Theme** (see above) and use the control:
   - On the toggle, press the button. The page switches at once.
   - On the icon control, click **Dark**, **Light** or **System**. The change
     applies at once.
   - On the dropdown, open **Theme** in the top bar and pick the name.

## Saved choice

- Choosing a theme saves it in the browser's local storage under the key
  `orbit.dashboard.theme`, for the address the dashboard is open at.
- A later visit to that address reopens with the saved choice. The saved choice
  applies before the styles load.
- With no saved choice, or a saved value other than `dark`, `light` or `system`,
  the dashboard opens in Dark.
- On the toggle, a saved `system` from an earlier build is replaced at the first
  visit by the theme the browser reports then, and that theme is saved as
  `light` or `dark`. The page does not change again when the operating system
  does.
- Each address keeps its own choice. `http://localhost:7878` and
  `http://127.0.0.1:7878` are different addresses, and so are an
  `orbit web connect` tunnel port and a Tailscale Serve name.
- A tab that is already open keeps its choice until it reloads.
- If the browser blocks local storage, the choice applies to the current tab
  only, and a reload returns to Dark.

## System

The toggle has no System choice. The dashboard stays in the theme you chose and
does not follow a change of the operating system's appearance while it is open.

On the icon control and the dropdown, System shows Light when the browser
reports a light appearance and Dark otherwise, and an open tab follows an
operating-system change without a reload. Dark and Light ignore the operating
system's setting.

## Verify

On the toggle, these steps hold whichever theme the page starts in:

1. Read the starting theme from the button. A sun with the name **Switch to light
   theme** means the page is dark; a moon with **Switch to dark theme** means it
   is light.
2. Press the button. The page switches to the other theme, and the icon and name
   flip with it. From dark, the moon shows and the name becomes **Switch to dark
   theme**; from light, the sun shows and the name becomes **Switch to light
   theme**.
3. Reload. The page opens in the theme you pressed to, and the button still shows
   the same icon and name, which confirms the saved choice.
4. Confirm the default: remove the `orbit.dashboard.theme` entry from the
   dashboard's local storage in the browser's developer tools, or open the
   dashboard in a private window, then reload. It opens in Dark, with the sun
   showing and the name **Switch to light theme**.
5. Set the entry to `system` with the operating system at light appearance, then
   reload. The page is light, and `localStorage.getItem("orbit.dashboard.theme")`
   now returns `"light"`.

On an icon-control or dropdown build (earlier versions):

1. Choose **Light**. The page turns light. On the icon control the sun is
   selected; on the dropdown the box shows **Light**.
2. Reload. The page opens light and the control still shows Light.
3. Choose **System**. With the operating system set to light appearance the page
   is light; switch it to dark appearance and the page turns dark, with no
   reload.
4. Choose **Dark** and change the operating system's appearance. The page stays
   dark.

On every build, to read the applied theme exactly, run
`document.documentElement.dataset.theme` in the browser's developer console. It
prints `"dark"` or `"light"`, never `"system"`. To read the chosen value, run
`document.querySelector("#dashboard-theme input:checked").value` on the icon
control, or `document.getElementById("dashboard-theme").value` on the dropdown.
On the toggle, read `document.getElementById("dashboard-theme").getAttribute("aria-label")`.

A result that differs from these steps usually means a different address: check
the address bar, because each address has its own saved choice.
