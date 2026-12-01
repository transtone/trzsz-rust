// Go-side interop harness: drives the real trzsz-go client (the library tssh
// embeds) against our Rust `trz` over pipes, optionally through a tunnel.
package main

import (
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"strings"
	"time"

	"github.com/trzsz/trzsz-go/trzsz"
)

type emptyReader struct{}

func (emptyReader) Read(p []byte) (int, error) { return 0, io.EOF }

type nopWriteCloser struct{}

func (nopWriteCloser) Write(p []byte) (int, error) { return len(p), nil }
func (nopWriteCloser) Close() error               { return nil }

type teeWriteCloser struct {
	Writer io.Writer
	closer io.Closer
}

func (t *teeWriteCloser) Write(p []byte) (int, error) { return t.Writer.Write(p) }
func (t *teeWriteCloser) Close() error               { return t.closer.Close() }

func main() {
	server := flag.String("server", "", "rust trz binary")
	cwd := flag.String("cwd", ".", "server working directory")
	upload := flag.String("upload", "", "file to upload")
	download := flag.String("download", "", "directory to receive into")
	tunnel := flag.Bool("tunnel", false, "install a tunnel connector")
	rawFile := flag.String("raw", "", "dump the server output bytes here")
	flag.Parse()

	trzsz.SetAffectedByWindows(false)

	cmd := exec.Command(*server, strings.Fields(os.Getenv("SERVER_ARGS"))...)
	cmd.Dir = *cwd
	if *rawFile != "" {
		if f, err := os.Create(*rawFile + ".stderr"); err == nil {
			defer f.Close()
			cmd.Stderr = f
		}
	} else {
		cmd.Stderr = os.Stderr
	}
	serverIn, err := cmd.StdinPipe()
	if err != nil {
		panic(err)
	}
	serverOut, err := cmd.StdoutPipe()
	if err != nil {
		panic(err)
	}
	if err := cmd.Start(); err != nil {
		panic(err)
	}

	serverOutPipe, serverOutPump := io.Pipe()
	var out io.Reader = serverOutPipe
	if *rawFile != "" {
		if f, err := os.Create(*rawFile); err == nil {
			defer f.Close()
			out = io.TeeReader(serverOutPipe, f)
		}
	}

	var in io.WriteCloser = serverIn
	if *rawFile != "" {
		if f, err := os.OpenFile(*rawFile+".client", os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o644); err == nil {
			defer f.Close()
			in = &teeWriteCloser{Writer: io.MultiWriter(serverIn, f), closer: serverIn}
		}
	}

	filter := trzsz.NewTrzszFilter(emptyReader{}, nopWriteCloser{}, in, out, trzsz.TrzszOptions{
		TerminalColumns: 80,
	})
	if *tunnel {
		filter.SetTunnelConnector(func(port int) net.Conn {
			fmt.Printf("tunnel: dialing 127.0.0.1:%d\n", port)
			conn, err := net.DialTimeout("tcp", fmt.Sprintf("127.0.0.1:%d", port), time.Second)
			fmt.Printf("tunnel: err=%v ok=%v\n", err, conn != nil)
			return conn
		})
	}

	result := make(chan error, 1)
	if *download != "" {
		filter.SetDefaultDownloadPath(*download)
		go io.Copy(serverOutPump, serverOut)
		go func() { _ = cmd.Wait(); result <- nil }()
		select {
		case err := <-result:
			if err != nil {
				fmt.Println("RESULT-ERROR:", err)
			} else {
				fmt.Println("RESULT-OK")
			}
		case <-time.After(40 * time.Second):
			fmt.Println("RESULT-TIMEOUT")
		}
		filter.Close()
		_ = cmd.Process.Kill()
		time.Sleep(300 * time.Millisecond)
		return
	}
	errCh, err := filter.OneTimeUpload([]string{*upload})
	if err != nil {
		fmt.Println("UPLOAD-SETUP-FAILED:", err)
		os.Exit(1)
	}
	go io.Copy(serverOutPump, serverOut)
	go func() {
		select {
		case err := <-errCh:
			result <- err
		case <-time.After(25 * time.Second):
			result <- nil
		}
	}()

	select {
	case err := <-result:
		if err != nil {
			fmt.Println("RESULT-ERROR:", err)
		} else {
			fmt.Println("RESULT-OK")
		}
	case <-time.After(40 * time.Second):
		fmt.Println("RESULT-TIMEOUT")
	}

	filter.Close()
	_ = cmd.Process.Kill()
	time.Sleep(300 * time.Millisecond)
}
