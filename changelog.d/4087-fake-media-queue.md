---
kind: added
---
Android prototypes play media queues on the fake player: `media.next`, `previous`, `skipTo`, `setShuffle`, `setRepeat`, `setRate` and `setSleepTimer` work, `media.itemChanged` fires, and `prototype {action: simulate, event: media.statusChanged, data: {player, advanceMs}}` moves the player's clock without playing anything
