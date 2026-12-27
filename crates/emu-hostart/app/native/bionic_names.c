// PROOF for simee#5573, not for merging. Each name of Android's C library that is answered, and how (bionic.c).
#if defined(__APPLE__) && defined(__aarch64__)
static const struct { const char *name; void *what; } bionic_names[] = {
#define DIRECT(f) {#f, (void *)f},
#define ADAPTER(f, by) {#f, (void *)by},
  // The same arguments, results, errno values and meaning.
  DIRECT(atoi) DIRECT(calloc) DIRECT(close) DIRECT(free) DIRECT(getenv) DIRECT(isatty) DIRECT(malloc) DIRECT(memchr) DIRECT(memcmp) DIRECT(memcpy)
  DIRECT(memmove) DIRECT(memset) DIRECT(nanosleep) DIRECT(posix_memalign) DIRECT(pthread_detach) DIRECT(pthread_self) DIRECT(strcmp) DIRECT(strlen)
  DIRECT(strncmp) DIRECT(wcslen) DIRECT(wmemchr)
  // Not among C++'s own imports: the test library's.
  DIRECT(atan2) DIRECT(cbrt) DIRECT(cos) DIRECT(erf) DIRECT(exp) DIRECT(fmod) DIRECT(getuid) DIRECT(gmtime) DIRECT(hypot) DIRECT(log) DIRECT(log1p) DIRECT(pow) DIRECT(sin)
  DIRECT(sinh) DIRECT(strstr) DIRECT(tan) DIRECT(tgamma) DIRECT(time) DIRECT(usleep)

  // The C++ runtime's and the process's own.
  ADAPTER(__cxa_atexit, g_cxa_atexit) ADAPTER(__cxa_finalize, g_cxa_finalize) ADAPTER(__cxa_thread_atexit_impl, g_thread_atexit) ADAPTER(__errno, g_errno)
  ADAPTER(__register_atfork, g_register_atfork) ADAPTER(__stack_chk_fail, g_stack_chk_fail) ADAPTER(__system_property_get, g_property_get) ADAPTER(abort, g_abort)
  ADAPTER(android_set_abort_message, g_set_abort_message) ADAPTER(dl_iterate_phdr, g_dl_iterate_phdr) ADAPTER(exit, g_exit) ADAPTER(getauxval, g_getauxval)
  ADAPTER(ioctl, g_ioctl) ADAPTER(realloc, g_realloc) ADAPTER(syscall, g_syscall) ADAPTER(sysconf, g_sysconf) ADAPTER(clock_gettime, g_clock_gettime) ADAPTER(clock_getres, g_clock_getres)
  ADAPTER(dladdr, g_dladdr) ADAPTER(dlclose, g_dlclose) ADAPTER(dlerror, g_dlerror) ADAPTER(dlopen, g_dlopen) ADAPTER(dlsym, g_dlsym) ADAPTER(gettid, g_gettid)
  // The log.
  ADAPTER(__android_log_print, g_log_print) ADAPTER(__android_log_vprint, g_log_vprint) ADAPTER(__android_log_write, g_log_write)
  ADAPTER(closelog, g_closelog) ADAPTER(openlog, g_openlog) ADAPTER(syslog, g_syslog)
  // errno's texts.
  ADAPTER(__gnu_strerror_r, g_gnu_strerror_r) ADAPTER(strerror, g_strerror) ADAPTER(strerror_r, g_strerror_r)
  // Threads.
  ADAPTER(pthread_attr_destroy, g_attr_destroy) ADAPTER(pthread_attr_init, g_attr_init) ADAPTER(pthread_attr_setdetachstate, g_attr_setdetachstate) ADAPTER(pthread_attr_setstacksize, g_attr_setstacksize)
  ADAPTER(pthread_cond_broadcast, g_cond_broadcast) ADAPTER(pthread_cond_clockwait, g_cond_clockwait) ADAPTER(pthread_cond_destroy, g_cond_destroy) ADAPTER(pthread_cond_init, g_cond_init)
  ADAPTER(pthread_cond_signal, g_cond_signal) ADAPTER(pthread_cond_timedwait, g_cond_timedwait) ADAPTER(pthread_cond_wait, g_cond_wait) ADAPTER(pthread_condattr_destroy, g_condattr_destroy)
  ADAPTER(pthread_condattr_init, g_condattr_init) ADAPTER(pthread_condattr_setclock, g_condattr_setclock) ADAPTER(pthread_create, g_pthread_create) ADAPTER(pthread_getspecific, g_getspecific)
  ADAPTER(pthread_join, g_pthread_join) ADAPTER(pthread_key_create, g_key_create) ADAPTER(pthread_key_delete, g_key_delete) ADAPTER(pthread_mutex_destroy, g_mutex_destroy)
  ADAPTER(pthread_mutex_init, g_mutex_init) ADAPTER(pthread_mutex_lock, g_mutex_lock) ADAPTER(pthread_mutex_trylock, g_mutex_trylock) ADAPTER(pthread_mutex_unlock, g_mutex_unlock)
  ADAPTER(pthread_mutexattr_destroy, g_mutexattr_destroy) ADAPTER(pthread_mutexattr_init, g_mutexattr_init) ADAPTER(pthread_mutexattr_settype, g_mutexattr_settype) ADAPTER(pthread_once, g_once)
  ADAPTER(pthread_rwlock_destroy, g_rwlock_destroy) ADAPTER(pthread_rwlock_init, g_rwlock_init) ADAPTER(pthread_rwlock_rdlock, g_rwlock_rdlock) ADAPTER(pthread_rwlock_tryrdlock, g_rwlock_tryrdlock)
  ADAPTER(pthread_rwlock_trywrlock, g_rwlock_trywrlock) ADAPTER(pthread_rwlock_unlock, g_rwlock_unlock) ADAPTER(pthread_rwlock_wrlock, g_rwlock_wrlock) ADAPTER(pthread_setname_np, g_pthread_setname_np)
  ADAPTER(pthread_setspecific, g_setspecific)
  // Files.
  ADAPTER(chdir, g_chdir) ADAPTER(chmod, g_chmod) ADAPTER(closedir, g_closedir) ADAPTER(dirfd, g_dirfd) ADAPTER(fchmod, g_fchmod) ADAPTER(fchmodat, g_fchmodat) ADAPTER(fdopendir, g_fdopendir)
  ADAPTER(fstat, g_fstat) ADAPTER(fstatat, g_fstatat) ADAPTER(ftruncate, g_ftruncate) ADAPTER(getcwd, g_getcwd) ADAPTER(link, g_link) ADAPTER(lseek, g_lseek) ADAPTER(lstat, g_lstat)
  ADAPTER(mkdir, g_mkdir) ADAPTER(open, g_open) ADAPTER(openat, g_openat) ADAPTER(opendir, g_opendir) ADAPTER(pathconf, g_pathconf) ADAPTER(pipe2, g_pipe2) ADAPTER(read, g_read)
  ADAPTER(readdir, g_readdir) ADAPTER(readlink, g_readlink) ADAPTER(realpath, g_realpath) ADAPTER(remove, g_remove) ADAPTER(rename, g_rename) ADAPTER(rmdir, g_rmdir) ADAPTER(sendfile, g_sendfile)
  ADAPTER(stat, g_stat) ADAPTER(statvfs, g_statvfs) ADAPTER(symlink, g_symlink) ADAPTER(truncate, g_truncate) ADAPTER(umask, g_umask) ADAPTER(unlinkat, g_unlinkat)
  ADAPTER(utimensat, g_utimensat) ADAPTER(write, g_write)
  // Streams, which may be one of __sF's.
  ADAPTER(__sF, g_sF) ADAPTER(stderr, &g_stderr) ADAPTER(stdin, &g_stdin) ADAPTER(stdout, &g_stdout)
  ADAPTER(fclose, g_fclose) ADAPTER(fdopen, g_fdopen) ADAPTER(feof, g_feof) ADAPTER(ferror, g_ferror) ADAPTER(fflush, g_fflush) ADAPTER(fgets, g_fgets) ADAPTER(fileno, g_fileno)
  ADAPTER(fopen, g_fopen) ADAPTER(fputc, g_fputc) ADAPTER(fputs, g_fputs) ADAPTER(fputwc, g_fputwc) ADAPTER(fread, g_fread) ADAPTER(fseek, g_fseek) ADAPTER(fseeko, g_fseek)
  ADAPTER(ftell, g_ftello) ADAPTER(ftello, g_ftello) ADAPTER(fwrite, g_fwrite) ADAPTER(getc, g_getc) ADAPTER(getwc, g_getwc) ADAPTER(puts, g_puts) ADAPTER(setbuf, g_setbuf)
  ADAPTER(ungetc, g_ungetc) ADAPTER(ungetwc, g_ungetwc)
  // Variable arguments.
  ADAPTER(asprintf, g_asprintf) ADAPTER(fprintf, g_fprintf) ADAPTER(printf, g_printf) ADAPTER(snprintf, g_snprintf) ADAPTER(sprintf, g_sprintf) ADAPTER(sscanf, g_sscanf)
  ADAPTER(swprintf, g_swprintf) ADAPTER(vasprintf, g_vasprintf) ADAPTER(vfprintf, g_vfprintf) ADAPTER(vsnprintf, g_vsnprintf) ADAPTER(vsscanf, g_vsscanf) ADAPTER(vswprintf, g_vswprintf)
  // Numbers.
  ADAPTER(strtod, g_strtod) ADAPTER(strtof, g_strtof) ADAPTER(strtol, g_strtoll) ADAPTER(strtold, g_strtold) ADAPTER(strtold_l, g_strtold) ADAPTER(strtoll, g_strtoll) ADAPTER(strtoll_l, g_strtoll)
  ADAPTER(strtoul, g_strtoull) ADAPTER(strtoull, g_strtoull) ADAPTER(strtoull_l, g_strtoull) ADAPTER(wcstod, g_wcstod) ADAPTER(wcstof, g_wcstof) ADAPTER(wcstol, g_wcstoll)
  ADAPTER(wcstold, g_wcstold) ADAPTER(wcstoll, g_wcstoll) ADAPTER(wcstoul, g_wcstoull) ADAPTER(wcstoull, g_wcstoull)
  // Locales and wide characters.
  ADAPTER(__ctype_get_mb_cur_max, g_mb_cur_max) ADAPTER(btowc, g_btowc) ADAPTER(freelocale, g_freelocale) ADAPTER(localeconv, g_localeconv) ADAPTER(newlocale, g_newlocale)
  ADAPTER(setlocale, g_setlocale) ADAPTER(uselocale, g_uselocale) ADAPTER(iswalpha_l, g_iswalpha_l) ADAPTER(iswblank_l, g_iswblank_l) ADAPTER(iswcntrl_l, g_iswcntrl_l)
  ADAPTER(iswdigit_l, g_iswdigit_l) ADAPTER(iswlower_l, g_iswlower_l) ADAPTER(iswprint_l, g_iswprint_l) ADAPTER(iswpunct_l, g_iswpunct_l) ADAPTER(iswspace_l, g_iswspace_l)
  ADAPTER(iswupper_l, g_iswupper_l) ADAPTER(iswxdigit_l, g_iswxdigit_l) ADAPTER(mbrlen, g_mbrlen) ADAPTER(mbrtowc, g_mbrtowc) ADAPTER(mbsinit, g_mbsinit) ADAPTER(mbsnrtowcs, g_mbsnrtowcs)
  ADAPTER(mbsrtowcs, g_mbsrtowcs) ADAPTER(mbtowc, g_mbtowc) ADAPTER(strcoll_l, g_strcoll_l) ADAPTER(strftime_l, g_strftime_l) ADAPTER(strxfrm_l, g_strxfrm_l) ADAPTER(tolower_l, g_tolower_l)
  ADAPTER(toupper_l, g_toupper_l) ADAPTER(towlower_l, g_towlower_l) ADAPTER(towupper_l, g_towupper_l) ADAPTER(wcrtomb, g_wcrtomb) ADAPTER(wcscoll_l, g_wcscoll_l) ADAPTER(wcsnrtombs, g_wcsnrtombs)
  ADAPTER(wcsrtombs, g_wcsrtombs) ADAPTER(wcsxfrm_l, g_wcsxfrm_l) ADAPTER(wctob, g_wctob) ADAPTER(wmemcmp, g_wmemcmp)
};
static void *bionic(const char *name) {
  for (size_t i = 0; i < sizeof bionic_names / sizeof *bionic_names; i++) if (!strcmp(name, bionic_names[i].name)) return bionic_names[i].what;
  return 0;
}
#endif
