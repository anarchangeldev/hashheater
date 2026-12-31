# Checking a fleet on real machines

What the tests can't reach: real networks, sleep, two operating systems. Do it
once before a release that touches the fleet, with two machines (A has the
fleet, B joins) and heating **off** on both.

The log is `hashheater.log` in the data folder (Settings → About → Open
data folder). When a link doesn't come up, start with `HASHHEATER_LOG=debug`: it
then says why each try failed.

| # | Do | Must be seen |
|---|---|---|
| 1 | Copy `config.json` of both aside. Turn the fleet on on both | Each shows the other within a minute. The system's firewall asks at most once |
| 2 | A: "Start a new fleet here" | A shows a password; "No other machine is linked" |
| 3 | B: "Ask A to let me in" | The same 6 digits on both, within seconds |
| 4 | Approve on A, "Yes, the same" on B | B says "Joined through A"; both logs: `fleet link to … is up` |
| 5 | B: Rooms in the fleet → "Move this machine here" at A's room | One room with both machines; its description on B is A's |
| 6 | Make A main | "main" at A on both. Same temperature on both within 0.1 °C |
| 7 | Say people = 1 on B | A shows it within 3 s. Then put it back |
| 8 | Close A's window | Nothing changes on B: A goes on in the tray |
| 9 | Quit A | B "fills in" within a minute and its temperature doesn't jump |
| 10 | Start A again | Linked again without asking; A leads again |
| 11 | Put B to sleep for ten minutes, wake it | Linked again within a minute; the same temperature as A |
| 12 | Move B to another network (a phone's hotspot) | B: "Fleet is paused here". It asks before sharing there |
| 13 | A third machine or a browser without the password: open A's `/api/snapshot` | No people, no cat, no learned offset |
| 14 | Restart B with "start with the computer" on | HashHeater in the tray, no window, linked, heating off |

Afterwards look at both logs for `WARN` and `ERROR`. Don't enter a made-up
temperature with 📍: the room would learn from it.
