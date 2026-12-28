// Command install installs simee, starts it and lists the devices, with everything of simee's in one directory.
//
//	cd clients/go && go run ./examples/install /work/simee
//
// The first run downloads the release this client was made for (simee.Version); later ones use what is there.
// The server it starts keeps running when the program ends.
package main

import (
	"context"
	"errors"
	"fmt"
	"log"
	"os"
	"path/filepath"

	simee "simee.dev/go"
)

func main() {
	log.SetFlags(0)
	if len(os.Args) != 2 {
		log.Fatal("usage: install DIRECTORY")
	}
	if err := run(context.Background(), os.Args[1]); err != nil {
		log.Fatal(err)
	}
}

func run(ctx context.Context, dir string) error {
	here, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	options := simee.Options{
		Start: "simee", Install: true,
		InstallDir: filepath.Join(here, "bin"), StateDir: filepath.Join(here, "state"),
		CacheDir: filepath.Join(here, "cache"), DownloadDir: filepath.Join(here, "download"),
	}
	var missing *simee.NotInstalledError
	if found, err := simee.Find(ctx, options); err == nil {
		fmt.Println("already installed:", found.Version)
	} else if errors.As(err, &missing) {
		fmt.Println("not installed: getting", simee.Version)
	} else {
		return err
	}
	client, err := simee.Connect(ctx, options)
	if err != nil {
		return err
	}
	defer client.Close()
	found, err := simee.Find(ctx, options)
	if err != nil {
		return err
	}
	fmt.Println("simee:", found.Path, found.Version)
	devices, err := client.Devices(ctx, simee.DevicesParams{})
	if err != nil {
		return err
	}
	fmt.Println("devices:", len(devices))
	for _, d := range devices {
		fmt.Println(" ", d.Platform, d.Name, d.State)
	}
	return nil
}
