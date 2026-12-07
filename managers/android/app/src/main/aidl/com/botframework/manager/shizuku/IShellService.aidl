package com.botframework.manager.shizuku;

// Runs `sh -c <cmd>` inside the Shizuku user-service process (shell uid 2000, no root).
// Each started process gets a handle; its stdin/stdout/stderr come back as pipes.
interface IShellService {
    // Reserved by Shizuku: called when the service is removed.
    void destroy() = 16777114;

    void exit() = 1;

    int start(String cmd) = 2;

    // Write end of the process stdin (close it to send EOF). Each pipe can be fetched once.
    ParcelFileDescriptor stdinPipe(int handle) = 3;

    ParcelFileDescriptor stdoutPipe(int handle) = 4;

    ParcelFileDescriptor stderrPipe(int handle) = 5;

    // The exit code, or -2147483648 while the process is running.
    int exitCode(int handle) = 6;

    void kill(int handle) = 7;

    void release(int handle) = 8;

    int uid() = 9;
}
