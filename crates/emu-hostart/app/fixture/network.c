// What an app's own library has of the network and of the phone's certificates (Online.kt): the same on a phone on
// Wi-Fi. Built with the NDK's clang, and checked in as libnetwork.so:
//   clang --target=aarch64-linux-android26 -O1 -fvisibility=hidden -shared -s -Wl,--build-id=none -o libnetwork.so network.c
// and again for x86-64 Linux, as libnetwork.x86_64.so:
//   clang --target=x86_64-linux-android26 -O1 -fvisibility=hidden -shared -s -Wl,--build-id=none -o libnetwork.x86_64.so network.c
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <jni.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

// Where the server is: this phone itself, unless Shaping.kt says another address.
static const char *server_address = "127.0.0.1";
static char server_said[64];

static struct sockaddr_in server(int port) {
    struct sockaddr_in at = {.sin_family = AF_INET, .sin_port = htons(port)};
    inet_pton(AF_INET, server_address, &at.sin_addr);
    return at;
}

// Sends `word` and a line's end to the server, and writes what comes back into `to`.
static void ask(char *to, size_t room, int kind, int port, const char *word) {
    struct sockaddr_in at = server(port);
    struct timeval wait = {.tv_sec = 3};
    char line[64];
    int s = socket(AF_INET, kind, 0);
    if (s < 0 || connect(s, (struct sockaddr *)&at, sizeof at) != 0) {
        snprintf(to, room, "errno %d", errno);
    } else {
        setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &wait, sizeof wait);
        int n = snprintf(line, sizeof line, "%s\n", word);
        ssize_t got = send(s, line, n, 0) == n ? recv(s, line, sizeof line - 1, 0) : -1;
        if (got < 0) {
            snprintf(to, room, "errno %d", errno);
        } else {
            line[got] = 0;
            line[strcspn(line, "\n")] = 0;
            snprintf(to, room, "%s", line);
        }
    }
    if (s >= 0) close(s);
}

static int looked_up(const char *name) {
    struct addrinfo *found = NULL;
    int error = getaddrinfo(name, NULL, NULL, &found);
    if (error == 0) freeaddrinfo(found);
    return error;
}

// How many certificates the folder has, more than a hundred or not, and whether one of them reads as a certificate.
static void trusted(char *to, size_t room, const char *folder) {
    DIR *dir = opendir(folder);
    if (!dir) {
        snprintf(to, room, "errno %d", errno);
        return;
    }
    int count = 0, read = 0;
    struct dirent *one;
    while ((one = readdir(dir))) {
        if (one->d_name[0] == '.') continue;
        if (count++ == 0) {
            char path[512], start[28] = {0};
            snprintf(path, sizeof path, "%s/%s", folder, one->d_name);
            FILE *file = fopen(path, "r");
            if (file) {
                read = fread(start, 1, sizeof start - 1, file) > 0 && strncmp(start, "-----BEGIN", 10) == 0;
                fclose(file);
            }
        }
    }
    closedir(dir);
    snprintf(to, room, "many %d, reads %d", count > 100, read);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Online_library(JNIEnv *env, jobject self, jint port, jstring datagrams) {
    char tcp[64], udp[64], refused[64], before[64], after[64], all[512];
    (void)self;
    ask(tcp, sizeof tcp, SOCK_STREAM, port, "tcp");
    const char *to = (*env)->GetStringUTFChars(env, datagrams, NULL);
    server_address = to;
    ask(udp, sizeof udp, SOCK_DGRAM, port, "udp");
    server_address = "127.0.0.1";
    (*env)->ReleaseStringUTFChars(env, datagrams, to);
    ask(refused, sizeof refused, SOCK_STREAM, 1, "tcp");
    trusted(before, sizeof before, "/system/etc/security/cacerts");
    trusted(after, sizeof after, "/apex/com.android.conscrypt/cacerts");
    snprintf(all, sizeof all, "tcp %s; udp %s; refused %s; localhost %d; named %d; no such name %d; certificates %s; of conscrypt %s", tcp, udp,
             refused, looked_up("localhost"), looked_up("api.simee.invalid"), looked_up("nobody.invalid"), before, after);
    return (*env)->NewStringUTF(env, all);
}

// Shaping.kt: a socket the library keeps open while the network goes, and new ones after.
static int held = -1;

JNIEXPORT void JNICALL Java_simee_fixture_broadcasts_Shaping_server(JNIEnv *env, jobject self, jstring address) {
    const char *said = (*env)->GetStringUTFChars(env, address, NULL);
    (void)self;
    snprintf(server_said, sizeof server_said, "%s", said);
    server_address = server_said;
    (*env)->ReleaseStringUTFChars(env, address, said);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Shaping_hold(JNIEnv *env, jobject self, jint port) {
    struct sockaddr_in at = server(port);
    struct timeval wait = {.tv_sec = 1};
    char line[64] = {0}, said[80];
    (void)self;
    held = socket(AF_INET, SOCK_STREAM, 0);
    if (held < 0 || connect(held, (struct sockaddr *)&at, sizeof at) != 0) {
        snprintf(said, sizeof said, "errno %d", errno);
    } else {
        setsockopt(held, SOL_SOCKET, SO_RCVTIMEO, &wait, sizeof wait);
        ssize_t got = send(held, "lib\n", 4, 0) == 4 ? recv(held, line, sizeof line - 1, 0) : -1;
        line[strcspn(line, "\n")] = 0;
        snprintf(said, sizeof said, "%s", got > 0 ? line : "nothing");
    }
    return (*env)->NewStringUTF(env, said);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Shaping_rest(JNIEnv *env, jobject self) {
    char byte, said[32];
    (void)self;
    ssize_t got = recv(held, &byte, 1, 0);
    if (got == 0) snprintf(said, sizeof said, "end");
    else snprintf(said, sizeof said, "errno %d", got < 0 ? errno : 0);
    return (*env)->NewStringUTF(env, said);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Shaping_asked(JNIEnv *env, jobject self, jint port) {
    char tcp[64], udp[64], all[200];
    (void)self;
    ask(tcp, sizeof tcp, SOCK_STREAM, port, "lib");
    ask(udp, sizeof udp, SOCK_DGRAM, port, "lib");
    snprintf(all, sizeof all, "tcp %s; udp %s; name %d", tcp, udp, looked_up("api.simee.invalid"));
    return (*env)->NewStringUTF(env, all);
}

static long long now_ms(void) {
    struct timespec at;
    clock_gettime(CLOCK_MONOTONIC, &at);
    return (long long)at.tv_sec * 1000 + at.tv_nsec / 1000000;
}

static jstring number(JNIEnv *env, long long n) {
    char said[32];
    snprintf(said, sizeof said, "%lld", n);
    return (*env)->NewStringUTF(env, said);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Shaping_timed(JNIEnv *env, jobject self) {
    char byte = 0;
    (void)self;
    long long at = now_ms();
    if (send(held, "t\n", 2, 0) != 2 || recv(held, &byte, 1, 0) != 1) return number(env, -1);
    long long took = now_ms() - at;
    while (byte != '\n' && recv(held, &byte, 1, 0) == 1) {}
    return number(env, took);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Shaping_loaded(JNIEnv *env, jobject self, jint port) {
    static char room[65536];
    struct sockaddr_in to = server(port);
    int s = socket(AF_INET, SOCK_STREAM, 0);
    (void)self;
    long got = 0;
    long long took = -1;
    if (s >= 0 && connect(s, (struct sockaddr *)&to, sizeof to) == 0) {
        long long at = now_ms();
        if (send(s, "load\n", 5, 0) == 5) {
            for (ssize_t n; got < 1000000 && (n = read(s, room, sizeof room)) > 0;) got += n;
            if (got == 1000000) took = now_ms() - at;
        }
    }
    if (s >= 0) close(s);
    return number(env, took);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Shaping_dropped(JNIEnv *env, jobject self, jint port) {
    struct sockaddr_in to = server(port);
    struct timeval wait = {.tv_usec = 100000};
    char byte[64];
    int s = socket(AF_INET, SOCK_DGRAM, 0), got = 0;
    (void)self;
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &wait, sizeof wait);
    for (int i = 0; i < 20; i++) sendto(s, "u\n", 2, 0, (struct sockaddr *)&to, sizeof to);
    while (got < 20 && recv(s, byte, sizeof byte, 0) > 0) got++;
    close(s);
    return number(env, got);
}

JNIEXPORT jstring JNICALL Java_simee_fixture_broadcasts_Shaping_looked(JNIEnv *env, jobject self) {
    char said[64];
    (void)self;
    int first = looked_up("api.simee.invalid"), second = looked_up("api.simee.invalid");
    snprintf(said, sizeof said, "%d %d %d", first != 0, second != 0, looked_up("api.simee.invalid") != 0);
    return (*env)->NewStringUTF(env, said);
}
