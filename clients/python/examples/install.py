"""Installs simee, starts it and lists the devices, with everything of simee's in one directory.

    python3 clients/python/examples/install.py /work/simee

The first run downloads the release this client was made for (`simee.VERSION`); later ones use what is there.
The server it starts keeps running when the program ends.
"""

import os
import sys

import simee


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit("usage: install.py DIRECTORY")
    here = os.path.abspath(sys.argv[1])
    install_dir = os.path.join(here, "bin")
    try:
        found = simee.find_simee(install_dir=install_dir)
        print(f"already installed: {found.version}")
    except simee.NotInstalled:
        print(f"not installed: getting {simee.VERSION}")
    with simee.Client(
        start=True,
        install=True,
        install_dir=install_dir,
        state_dir=os.path.join(here, "state"),
        cache_dir=os.path.join(here, "cache"),
        download_dir=os.path.join(here, "download"),
    ) as client:
        found = simee.find_simee(install_dir=install_dir)
        print(f"simee: {found.path} {found.version}")
        devices = client.devices()
        print(f"devices: {len(devices)}")
        for device in devices:
            print(f"  {device['platform']} {device['name']} {device['state']}")


if __name__ == "__main__":
    main()
