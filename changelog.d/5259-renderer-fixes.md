---
kind: fixed
---
With simee's own renderer (the default on Linux and Apple silicon Macs), an app that draws with Vulkan, such as one with a web page, no longer freezes for good on API 36 devices (#5259). On a Mac, that renderer also no longer keeps about 80 fences for each start of an app that is killed later, on API 30 (#5264). On API 33, an app that uses Vulkan from more than one thread no longer hangs with it (#5316).
