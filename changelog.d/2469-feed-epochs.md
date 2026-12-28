---
kind: changed
---
Feeds say when the device is a new boot and when something may have been lost (#2469). Android `logs_watch` and `failures_watch` answer `rebooted: true` to a cursor from another boot, and `logs_watch` then reads the new boot's log from its oldest line. A cursor ahead of a clock that was set back answers `missed` (`logs_watch`) or `missed_possible` (`failures_watch`) and goes on from now, instead of staying silent until the clock caught up. A `watch` feed that ended with events unread says `events_dropped: true`. `stream_start` answers the `bitrate` its encoder was opened with, and a `bitrate_note` when a stream that joined one asked for another.
