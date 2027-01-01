# failure-group fixtures

`mock-failure-group-N.txt` are `dumpsys dropbox --print` outputs (what `sim_guest::dropbox::parse`
reads) transcribed from `MockFailureGroup1..4.kt` in
<https://github.com/kaeawc/auto-mobile>, `android/desktop-core/src/main/kotlin/dev/jasonpearson/automobile/desktop/core/failures/`:

1. a `NullPointerException` in `LoginViewModel` (`data_app_crash`);
2. an ANR with `UserDao.getAllUsers`, `HomeViewModel.loadUsers` and `HomeFragment.onResume` on the main thread (`data_app_anr`);
3. `tapOn: Element not found`, a tool failure with no stack (an unparsable report);
4. an `IndexOutOfBoundsException` with androidx `RecyclerView` frames above `MessageListAdapter.onBindViewHolder` (`data_app_crash`).

Times, pids and the package line are invented; the messages and frames are the mocks'.
