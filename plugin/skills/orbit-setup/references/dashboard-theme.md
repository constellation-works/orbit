# Dashboard theme

The **Theme** control offers three choices: **Dark**, **Light** and **System**.
Orbit has used two forms of the control:

- **Icon control** (v0.58.0 and later, and post-v0.57.0 development builds that include the icon-choices change): three icon buttons.
  - **Dark** (moon): the default, the dark palette.
  - **Light** (sun): the light palette.
  - **System** (monitor): light or dark, following the operating system's
    appearance as the browser reports it. It follows a change to that setting
    while the tab is open.
- **Dropdown** (v0.56.0, v0.57.0, and post-v0.57.0 development builds before the icon-choices change): a box showing the current choice — **Dark**, **Light** or **System** (initially **Dark**) — whose accessible name is **Theme**, with no icons.

The choice belongs to one browser. Nothing on the host stores or configures it:
no `orbit config` key or server setting holds it. Theme selection appears in
Orbit 0.56.0 and later; an older dashboard has no **Theme** control.

## Find the control

- On builds with the **icon control** (v0.58.0 and later), find **Theme** in
  the dashboard's top bar on screens wider than 760 pixels. At 760 pixels or
  narrower, the control moves out of the top bar into the footer of the
  **More** dialog: choose **More** in the bottom navigation, then look in that
  dialog's footer for **Theme**.
- On builds with the **dropdown**, including v0.56.0, v0.57.0 and development
  builds before the icon-choices change, find **Theme** in the top bar at every
  width.
- Builds older than v0.56.0 have no **Theme** control.

## Which control you have

The icon control (v0.58.0 and later) has three buttons: **Dark** (moon),
**Light** (sun) and **System** (monitor). On a phone, open **More** and look in
the dialog's footer. The dropdown is a box labelled **Theme** that shows the
current choice — **Dark**, **Light** or **System** — and stays in the top bar,
including on phones.

To confirm in the browser's developer console, run
`document.getElementById("dashboard-theme").tagName`: it prints `"DIV"` for the
icon control and `"SELECT"` for the dropdown.

## Choose a theme

1. Open the dashboard. See [Dashboard](remote-access-dashboard.md#dashboard).
2. On an icon-control build, find **Theme** in **More** on a phone or in the
   top bar on a wider screen, then click the **Dark**, **Light** or **System**
   icon. On a dropdown build, open **Theme** in the top bar and pick the name.
   The change applies at once.

## Saved choice

- Choosing a theme saves it in the browser's local storage under the key
  `orbit.dashboard.theme`, for the address the dashboard is open at.
- A later visit to that address reopens with the saved choice. The saved choice
  applies before the styles load.
- With no saved choice, or a saved value other than `dark`, `light` or `system`,
  the dashboard opens in Dark.
- Each address keeps its own choice. `http://localhost:7878` and
  `http://127.0.0.1:7878` are different addresses, and so are an
  `orbit web connect` tunnel port and a Tailscale Serve name.
- A tab that is already open keeps its choice until it reloads.
- If the browser blocks local storage, the choice applies to the current tab
  only, and a reload returns to Dark.

## System

System shows Light when the browser reports a light appearance and Dark
otherwise. With System chosen, an open tab follows an operating-system change
without a reload. Dark and Light ignore the operating system's setting.

## Verify

1. Choose **Light**. The page turns light. On the icon control the sun is
   selected; on the dropdown the box shows **Light**.
2. Reload. The page opens light and the control still shows Light, which
   confirms the saved choice: the sun stays selected on the icon control, and
   **Light** stays in the dropdown.
3. Choose **System**. With the operating system set to light appearance the page
   is light; switch it to dark appearance and the page turns dark, with no
   reload.
4. Choose **Dark** and change the operating system's appearance. The page stays
   dark.
5. Confirm the default: remove the `orbit.dashboard.theme` entry from the
   dashboard's local storage in the browser's developer tools, or open the
   dashboard in a private window, then reload. It opens in Dark.
6. To read the applied theme exactly, run `document.documentElement.dataset.theme`
   in the browser's developer console. It prints `"dark"` or `"light"`, never
   `"system"`. To read the control's chosen value, run
   `document.getElementById("dashboard-theme").value` on the dropdown, or
   `document.querySelector("#dashboard-theme input:checked").value` on the icon
   control.

A result that differs from these steps usually means a different address: check
the address bar, because each address has its own saved choice.
