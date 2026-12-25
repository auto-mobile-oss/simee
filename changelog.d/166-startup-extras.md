---
kind: added
---
Android `startup_time` can compile the app first (`compile`), drop the page cache before each cold start (`drop_caches`, needs root) and also time until the app reports itself fully drawn (`fully_drawn`), as AutoMobile's `measureStartup` does.
