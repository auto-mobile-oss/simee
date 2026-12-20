// libsimee_props.so: the system property store, preloaded (LD_PRELOAD) so layoutlib's
// libandroid_runtime reads and writes properties here instead of its own.
//
// That library keeps its properties in its memory, derives ro.product.cpu.abilist* from
// ro.system.product.cpu.abilist* at load (empty then, since the image's build.prop isn't read yet)
// and refuses to set a ro.* property twice, so Build's static initializer finds no ABIs and fails.
// This store is seeded from the image's build.prop before anything loads (SIMEE_BUILD_PROP), so
// the derived properties come out right, and it lets a property be set again: a host has no
// init to own the ro.* rule.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define PROP_VALUE_MAX 92
#define PROP_NAME_MAX 32

struct prop {
  char *name;
  char value[PROP_VALUE_MAX];
  struct prop *next;
  unsigned serial;
};

static struct prop *head;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;

static struct prop *find(const char *name) {
  for (struct prop *p = head; p; p = p->next) {
    if (strcmp(p->name, name) == 0) return p;
  }
  return NULL;
}

static int put(const char *name, const char *value) {
  if (strlen(value) >= PROP_VALUE_MAX) return -1;
  pthread_mutex_lock(&lock);
  struct prop *p = find(name);
  if (!p) {
    p = calloc(1, sizeof *p);
    p->name = strdup(name);
    p->next = head;
    head = p;
  }
  strcpy(p->value, value);
  p->serial++;
  pthread_mutex_unlock(&lock);
  return 0;
}

__attribute__((constructor)) static void seed(void) {
  const char *path = getenv("SIMEE_BUILD_PROP");
  FILE *f = path ? fopen(path, "r") : NULL;
  if (!f) return;
  char line[512];
  while (fgets(line, sizeof line, f)) {
    char *eq = strchr(line, '=');
    if (line[0] == '#' || !eq) continue;
    *eq = 0;
    char *v = eq + 1;
    v[strcspn(v, "\r\n")] = 0;
    put(line, v);
    // A device's init derives ro.product.* from the partition's ro.<partition>.product.*.
    static const char sys[] = "ro.system.product.";
    if (strncmp(line, sys, sizeof sys - 1) == 0) {
      char derived[128];
      snprintf(derived, sizeof derived, "ro.product.%s", line + sizeof sys - 1);
      pthread_mutex_lock(&lock);
      int have = find(derived) != NULL;
      pthread_mutex_unlock(&lock);
      if (!have) put(derived, v);
    }
  }
  fclose(f);
}

int __system_property_set(const char *name, const char *value) { return put(name, value); }

int __system_property_get(const char *name, char *value) {
  pthread_mutex_lock(&lock);
  struct prop *p = find(name);
  int n = 0;
  if (p) {
    n = (int)strlen(p->value);
    memcpy(value, p->value, n + 1);
  } else {
    value[0] = 0;
  }
  pthread_mutex_unlock(&lock);
  return n;
}

// A property's handle is the record itself; its value is read through the callback.
const void *__system_property_find(const char *name) {
  pthread_mutex_lock(&lock);
  struct prop *p = find(name);
  pthread_mutex_unlock(&lock);
  return p;
}

void __system_property_read_callback(const void *pi, void (*cb)(void *, const char *, const char *, unsigned), void *cookie) {
  const struct prop *p = pi;
  pthread_mutex_lock(&lock);
  char v[PROP_VALUE_MAX];
  strcpy(v, p->value);
  unsigned serial = p->serial;
  pthread_mutex_unlock(&lock);
  cb(cookie, p->name, v, serial);
}
