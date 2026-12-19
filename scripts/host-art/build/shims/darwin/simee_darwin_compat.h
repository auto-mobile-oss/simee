/* Force-included (-include) into every C and C++ file of the macOS host ART build.
 * Maps glibc's large-file names to the plain macOS ones: off_t, struct stat and the file
 * calls are already 64-bit there. */
#ifndef SIMEE_DARWIN_COMPAT_H
#define SIMEE_DARWIN_COMPAT_H
#if defined(__APPLE__)

#include <sys/types.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>
#include <dirent.h>
#include <signal.h>

typedef off_t off64_t;
#define stat64 stat
#define fstat64 fstat
#define lstat64 lstat
#define fstatat64 fstatat
#define lseek64 lseek
#define pread64 pread
#define pwrite64 pwrite
#define ftruncate64 ftruncate
#define truncate64 truncate
#define open64 open
#define openat64 openat
#define creat64 creat
#define flock64 flock
#define F_SETLK64 F_SETLK
#define F_SETLKW64 F_SETLKW
#define F_GETLK64 F_GETLK
#define dirent64 dirent
#define readdir64 readdir
#define readdir64_r readdir_r
#define statvfs64 statvfs
#define fstatvfs64 fstatvfs
#define mmap64 mmap
#define fopen64 fopen

#endif
#endif
