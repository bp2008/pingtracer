PingTracer event logs
=====================

While a ping configuration runs, PingTracer writes its significant network events to a file in this folder named after
the configuration, if event logging is enabled in PingTracer's settings (it is off at first) and the configuration's
"Write an event log file" option is on.  It does not record every ping:
only outages, episodes of packet loss or high latency, route changes, and one line of statistics per host per hour.
A day without trouble is 24 lines per host, and every problem stands out.

The event logs and PingTracer's own log files (in the Logs folder) together stay under the "Log size limit" in
PingTracer's settings.  When they exceed it, the largest logs lose their oldest lines, and a comment below the file's
header says so; the small ones keep everything.  To keep lines for good, copy them to another folder.

Lines
-----
Lines starting with # are comments.  Every other line is:

    <date> <time> <host> <EVENT> key=value key=value ...

    2026-12-06 19:14:03 8.8.8.8 LOSS level=10% loss=14% lost=7/50 window=50s med=14ms base=13ms

date time  Local time.  The START line gives the UTC offset, and a TIMEZONE line records a change (daylight saving).
host       The host as entered in the configuration (an address, for a configuration that monitors a program), or "-"
           for the configuration as a whole.
EVENT      One word in capitals, below.
key=value  Values contain no spaces, except text in "double quotes".  Units are part of the value (ms, %).
           Durations look like 45s, 12m05s, 3h07m, 2d04h.  Times inside values look like 14:03:05 when on the line's
           date, else 2026-12-05T23:58:01.

A line is written once the event is certain: a few seconds after it, and for the _END lines a minute or two after.
Their start= and duration= give the exact times.

Latency values are round trip times in milliseconds:
    med   median: the typical latency
    p1    1st percentile: the fastest 1% of replies were this fast or faster (about the best this path can do)
    p99   99th percentile: the slowest 1% of replies were this slow or slower
    max   the slowest reply
    base  baseline: the lowest one-minute median of the last 2 hours, i.e. the latency of the idle network (it
          starts again when the route or the address pinged changes)

Events
------
START        Monitoring started, or event logging was enabled while monitoring.  mode=ping or mode=traceroute,
             interval= between pings, timeout=, hosts= (or process= for a configuration that monitors a program),
             utc_offset=, version=.
STOP         Monitoring stopped, or event logging was disabled.  Nothing is known about the time until the next START.
INTERVAL     The ping rate changed (interval=).  (Version 3.0.0-a4 and earlier could also log PAUSE: the rate was set
             to 0, and RESUME: pinging again.)
PROCESS      (program monitoring) state=running (instances=), stopped or waiting.
HOST         Pinging of a host began: ip= is the address pinged.
HOST_END     (program monitoring) The program stopped using the host, so it is no longer pinged.
UNRESOLVED   The host name could not be resolved (error=).  PingTracer keeps trying, and logs HOST when it succeeds.
TARGET       The host name now resolves to a different address, ip= (was=), which is pinged from then on.

STATS        Hourly summary, written at every full hour (and when monitoring stops) for the hour before it, or the part
             of it that was monitored (period=): sent= pings, lost=, loss=, p1= med= p99= max=, and if there were any,
             outage= (total time without replies) and route_changes=.

OUTAGE       No replies at all: at least 3 pings in a row lost, over at least 5 seconds.  start= is when the first
             unanswered ping was sent.
OUTAGE_END   Replies are back: start=, duration=, lost= pings.

LOSS         Packet loss reached a level: at least 1%, 10% or 30% of the pings in a recent window were lost.
             level=, loss= over the window, lost= (lost/sent), window= (its length), and med= base= meanwhile.
             Each level is judged over a window long enough to measure it: 1% over the last 500 pings (at least 1
             minute), 10% over the last 50 (at least 20 seconds), 30% over the last 20 (at least 10 seconds), never
             more than 15 minutes, and not before monitoring has run that long; at least 3 pings must be lost.  A
             level is left only when the loss falls below half of it, so loss wavering around a level gives one line,
             not many.  Only rises are logged: LOSS_END sums up the whole episode.  Loss during an outage is left to
             the OUTAGE lines.
LOSS_END     The loss episode is over: every level has been left, and no ping was lost for a minute.  start= (the
             first lost ping), duration= (to the last lost ping), sent=, lost=, loss= over the episode, peak= (the
             worst loss over the shortest window), outages= within it, and med= base=.

LATENCY      Latency rose to a level: the median of the replies of the last 10 seconds (at least the last 5 replies)
             is above base by 50 ms, 200 ms or 1000 ms (and by at least half of base).  level=, med=, base=, and loss=
             over the last minute or so.  A level is left below half of it; only rises are logged.
LATENCY_END  Latency has been normal for 2 minutes.  start=, duration= (to the last high reading), med= over the
             episode, base=, peak= (the highest 10-second median), max= (the slowest reply), loss= over the episode.

ROUTE        (traceroute) The route changed.  hops= (was=) if the destination's distance changed, then each hop that
             now answers from a different address, e.g. "ROUTE hops=13 was=12 8=192.0.2.201 9=192.0.2.209" (* for no
             address).  Changes within 10 seconds are one line.  At most 10 ROUTE lines per host per hour; STATS counts
             them all (route_changes=).  After a change of route, latency is measured from a new baseline: LATENCY is
             about queues filling up, while a longer or shorter route shows here and in STATS.
PATH         (traceroute) The route: hops=, then each hop's addresses, e.g. 3=10.0.0.1|10.0.0.2 (several: load
             balancing), or * for a hop that does not answer.  Logged 30 seconds after the route is found, and after an
             hour in which it changed.

from_hop= and hop_addr= (traceroute, on LOSS, LOSS_END, LATENCY and LATENCY_END)
             Where on the route the problem starts: the first hop from which every answering hop, up to the
             destination, shows at least half as much of it as the destination does (for loss: or not clearly less,
             allowing for chance when few pings were lost).  The problem is in that hop or in
             the link into it.  from_hop=1 is your own router or the connection to it (Wi-Fi, cable).  If from_hop is
             the destination's own hop number, only the destination showed it.  Routers along the way often answer
             slowly, or only some of the time, as a matter of course: only loss and latency beyond what is normal for
             each hop count.  For loss, it is given once the destination lost at least 5 pings.

Reading the log
---------------
Bufferbloat   LATENCY lines (often +200ms or more) with little or no loss, typically while something on the network
              uploads or downloads.  from_hop=1 or 2 points at your own internet connection.  The usual fix is smart
              queue management (SQM) on the router.
Link loss     LOSS lines whose med= stays near base=, without LATENCY lines: a noisy or failing link (Wi-Fi, cable,
              DSL), a faulty device, or a router dropping packets.  from_hop= says where.
Congestion    LOSS and LATENCY lines together: a link is full and its queue overflows.
Outages       OUTAGE lines.  When every host of a configuration has one at the same time, the problem is on the part of
              the route they share, usually your own connection.
Spikes        STATS lines with p99= or max= far above med=, but no LATENCY lines: short bursts of delay (common on
              Wi-Fi).
Background    STATS loss= below 1% without LOSS lines: occasional lost pings.  Below 0.1% is normal on the internet.

For scripts
-----------
Skip lines starting with #.  Split the rest on spaces: fields 1-2 are the date and time, 3 the host, 4 the event, and
the rest key=value (a value starting with a double quote runs to the next double quote).  Later versions may add keys
and events: ignore those you do not know.
