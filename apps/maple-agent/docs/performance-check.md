# Performance check

For a runtime performance comparison, use the same machine before and after
the change. Run this optional check in `apps/maple-agent` in the component
Nix shell with an authorized test account and a
[temporary profile](../README.md#launch-with-a-temporary-profile).

1. Run `just release`. Before launching, confirm the
   [service configuration](../README.md#configuration). This example uses
   private storage on macOS or Linux. In a fresh managed workspace, load
   `env/maple-agent.sh` and omit the line setting both XDG variables below.

   ```sh
   profile=$(mktemp -d /tmp/maple-perf.XXXXXXXX) && {
     log="$profile/startup.log"
     XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" \
       RUST_LOG=warn,maple_agent=debug ./target/release/maple-agent 2>"$log" &
     pid=$!
   }
   ```

   Once the window is open, `grep 'startup: window open' "$log"` gives
   the time from process start to the window.

2. Ask for a long streamed answer, such as a 1500-word essay, and note
   whether the transcript scrolls smoothly. Then read the memory in KB with
   `ps -o rss= -p "$pid"`.

3. To put numbers on "smoothly", start the release build with `MAPLE_FRAME_STATS=1`.
   gpui then draws the time each frame took to build and paint in a corner
   of the main window; `MAPLE_FRAME_STATS=full` adds percentiles over the
   last 1000 frames. A frame has 16.7 ms at 60 Hz and 8.3 ms at 120 Hz.
   Compare the same interaction before and after a change: a long answer
   streaming, a hover sweep down the sidebar, the composer expanding.

| Date | Build | Machine | Window open | Memory after a long answer | Streaming |
|---|---|---|---|---|---|
| 2026-10-07 | `93a235d2` | Apple M3 Max virtual machine, macOS 27.0.1 | 729 ms | 187 MB | Smooth |
