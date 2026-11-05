# Embassy weather API and LCD — Maix Dock M1W

Tested 2026-10-30 using stock ESP8285 AT 1.6.2, standard ST7789 LCD, existing USB
connection and private Cargo Wi-Fi settings. K210 SRAM boot only; K210/ESP flash
and SD were not written. Program: `embassy-kendryte/examples/async_weather.rs`.

## Observed result

[Hardware transcript](embassy-weather-sram-test.log):

- The board joined Wi-Fi and fetched current weather directly from
  api.open-meteo.com over HTTP port 80. No local relay or API key was used.
- The bounded HTTP/JSON path parsed update 1: **9.0 C**, WMO code **3 (overcast)**,
  for the default Vancouver example coordinates. This is a recorded API response,
  not a promise of current conditions at a later time.
- The composed weather screen and footer were sent through async LCD DMA.
- UART2 received **1,479 bytes with zero dropped bytes**. The concurrent 2 ms
  timer task reached **3,904 iterations** by the successful fetch/present and
  **6,911** during continuing countdown/serial observation.
- The refresh countdown advanced from 600 seconds to 593 seconds, and console
  UART echo passed. The example remains running for ten-minute refreshes.
- The user confirmed the Vancouver weather screen is **clean and readable**,
  including temperature, conditions, humidity, wind and the refresh countdown.

The screen includes temperature/feels-like Celsius, humidity, wind in km/h,
conditions, a simple weather icon, API-local timestamp and Open-Meteo attribution.
Vancouver is the default demonstration location; label/coordinates are configurable
through private K210_WEATHER_LOCATION/LATITUDE/LONGITUDE Cargo environment values.
No location is inferred from the user's Wi-Fi credentials or IP address.

## Behavior and bounds

One mutable Wi-Fi owner serializes AT operations. Networking uses the existing
interrupt-buffered UART2 adapter; LCD uses separate async DMA. The example
maintains a CPU RGB565 canvas and permanently retained uncached DMA staging.
Frames are composed before presenting, and countdown changes update the footer.
The default ten-minute refresh is a policy, not a hardware-tested full interval
in this initial run. Failures keep the previous reading marked STALE and retry
after 30 seconds with a reset/rejoin. A 90-second network deadline bounds reset,
join and HTTP exchange. The retry path exists but a physical RF outage was not
injected in this run.

The complete HTTP response is limited to 4,096 bytes. EOF-, Content-Length- and
chunked framing are supported; non-200 status, compression, conflicting lengths,
invalid chunks, missing fields and unreasonable values are rejected. Requests
use identity encoding and connection close. This example uses plain HTTP with
no TLS authentication; credentials are not sent to the weather API. The private
Cargo settings and compiled credential-bearing ELF are excluded from public
release inputs.

## Checks and sources

Three weather parser tests pass, covering the API schema/unknown fields/negative
temperatures, close/length/chunked bodies with trailers, and rejected status,
encoding, conflicting/truncated/overflowing lengths. Workspace example tests,
host all-target Clippy, RV64 weather Clippy/build, Python transport tests and
formatting pass. Existing +f/+d compiler warnings remain unchanged.

- [Open-Meteo API fields, units and WMO codes](https://open-meteo.com/en/docs)
- [Open-Meteo project and free non-commercial API](https://github.com/open-meteo/open-meteo)
