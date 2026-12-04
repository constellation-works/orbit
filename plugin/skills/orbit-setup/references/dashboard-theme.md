# Dashboard theme

The **Theme** control sits in the dashboard's top bar, beside **Notify** and
**New task**. It has three icon choices:

- **Dark** (moon): the default, the dark palette.
- **Light** (sun): the light palette.
- **System** (monitor): light or dark, following the operating system's appearance as the
  browser reports it. It follows a change to that setting while the tab is open.

The choice belongs to one browser. Nothing on the host stores or configures it:
no `orbit config` key or server setting holds it. Theme selection appears in Orbit
0.56.0 and later; an older dashboard has no **Theme** control.

## Choose a theme

1. Open the dashboard. See [Dashboard](remote-access-dashboard.md#dashboard).
2. In the top bar, choose **Dark**, **Light** or **System** in **Theme**. The
   change applies at once.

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

1. Choose **Light**. The page turns light and the sun is selected.
2. Reload. The page opens light and the sun is still selected, which confirms
   the saved choice.
3. Choose **System**. With the operating system set to light appearance the page
   is light; switch it to dark appearance and the page turns dark, with no reload.
4. Choose **Dark** and change the operating system's appearance. The page stays
   dark.
5. Confirm the default: remove the `orbit.dashboard.theme` entry from the
   dashboard's local storage in the browser's developer tools, or open the
   dashboard in a private window, then reload. It opens in Dark.
6. To read the applied theme exactly, run `document.documentElement.dataset.theme`
   in the browser's developer console. It prints `"dark"` or `"light"`, never
   `"system"`.

A result that differs from these steps usually means a different address: check
the address bar, because each address has its own saved choice.
