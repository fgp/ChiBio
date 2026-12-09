# Notes for the user manual

Material collected during development that belongs in the user manual once
it is written. Each note says what to recommend and why.

## Reducing flash writes: ext4 commit interval and dirty page expiry

**Recommendation** (user, 2026-12-09): on the controller's root filesystem,
raise the ext4 journal commit interval to about 2 minutes, and the kernel's
dirty page expiry to match:

* `/etc/fstab`: add `commit=120` to the root filesystem's options (default
  5 s), e.g. `rw,noatime,commit=120,errors=remount-ro`; then
  `mount -o remount /` or reboot.
* `/etc/sysctl.d/90-chibio.conf`: `vm.dirty_expire_centisecs = 12000`
  (default 3000 = 30 s); then `sysctl --system`.

**Why.** The experiment database (SQLite, WAL mode, `synchronous=NORMAL`)
does not `fsync` on commit, but the kernel writes dirty pages to the eMMC
anyway: ext4 commits its journal every 5 s (in `data=ordered` mode together
with the data of newly allocated blocks), and the page cache writes out
pages older than 30 s. Every reactor commits once a minute, so each commit
currently reaches the flash within seconds. With 2 minutes, consecutive
commits that change the same database pages are merged in RAM before they
are written, which reduces the write volume and the wear of the eMMC
(docs/STATE.md §2, docs/SQLITE-STORAGE-PLAN.md).

**Cost.** Both settings apply to the whole system: a power cut or kernel
crash loses up to about 2 minutes of everything written on the device (the
experiment database, logs, system files) instead of about 5–30 s. A crash
of a Chi.Bio process loses nothing extra, since the data is already in the
page cache. The experiment database is not corrupted by this; at worst its
last commits are lost.

**Not applied by default.** These are system settings outside
`/root/chibio`; the Chi.Bio software does not change them. Measure before
and after (e.g. `/sys/block/mmcblk1/stat`, field 7: sectors written).
