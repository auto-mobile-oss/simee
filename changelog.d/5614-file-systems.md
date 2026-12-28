---
kind: added
---
`simee doctor` tries the file systems its directories are on and says what each can't do and what that costs: clones, holes, file locks, sockets, private files, `noexec`, network drives. `emu` refuses to start a device where file locks keep nobody out, and no longer calls that "already running". `simee relocate` removes the original on an NFS drive too; it stopped there with "Directory not empty".
