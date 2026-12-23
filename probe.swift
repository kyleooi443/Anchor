// Read-only test: which open windows reveal their file or link?
// Run: swift probe.swift          (counts only)
//      swift probe.swift --show   (also prints titles and paths)
import AppKit
import ApplicationServices

// Open files that count as the user's own work, not app internals.
func isUserFile(_ path: String, home: String) -> Bool {
    path.hasPrefix(home + "/") && !path.hasPrefix(home + "/Library/")
        && !path.split(separator: "/").contains { $0.hasPrefix(".") }
}
assert(isUserFile("/Users/a/Documents/x.txt", home: "/Users/a"))
assert(!isUserFile("/Users/a/Library/x.db", home: "/Users/a"))
assert(!isUserFile("/Users/a/.zshrc", home: "/Users/a"))

func attr(_ element: AXUIElement, _ name: String) -> AnyObject? {
    var value: AnyObject?
    return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
}

// Regular files the process holds open (a second clue when the window says nothing).
func openFiles(_ pid: pid_t) -> [String] {
    let task = Process()
    task.executableURL = URL(fileURLWithPath: "/usr/sbin/lsof")
    task.arguments = ["-a", "-p", "\(pid)", "-d", "0-999", "-Ftn"]
    let pipe = Pipe()
    task.standardOutput = pipe
    task.standardError = FileHandle.nullDevice
    guard (try? task.run()) != nil else { return [] }
    let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
    var type = "", files: [String] = []
    for line in output.split(separator: "\n") {
        if line.hasPrefix("t") { type = String(line.dropFirst()) }
        if line.hasPrefix("n"), type == "REG" { files.append(String(line.dropFirst())) }
    }
    return files.filter { isUserFile($0, home: NSHomeDirectory()) }
}

guard AXIsProcessTrusted() else {
    print("NO ACCESS: allow the app running this under System Settings > Privacy & Security > Accessibility.")
    exit(1)
}

let show = CommandLine.arguments.contains("--show")
var total = 0, hits = 0
for app in NSWorkspace.shared.runningApplications where app.activationPolicy == .regular {
    let element = AXUIElementCreateApplication(app.processIdentifier)
    let windows = attr(element, kAXWindowsAttribute) as? [AXUIElement] ?? []
    let documents = windows.map { attr($0, kAXDocumentAttribute) as? String }
        .map { $0?.isEmpty == true ? nil : $0 }  // some apps answer with "", which is not a hit
    let found = documents.compactMap { $0 }.count
    let files = openFiles(app.processIdentifier)
    total += windows.count
    hits += found
    print("\(app.localizedName ?? "?"): \(windows.count) window(s), \(found) with file/link, \(files.count) other open file(s)")
    if show {
        for (window, document) in zip(windows, documents) {
            print("    title: \(attr(window, kAXTitleAttribute) as? String ?? "-")")
            if let document { print("    file:  \(document)") }
        }
        for file in files { print("    open:  \(file)") }
    }
}
print("\nHit rate: \(hits) of \(total) windows revealed a file or link.")
print("Windows on other desktops or in full screen may be missing.")
