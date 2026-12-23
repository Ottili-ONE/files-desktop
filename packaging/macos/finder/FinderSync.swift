// Ottili Files in the Finder: a mark on each file and two menu entries. NOT VERIFIED: it compiles on the build
// server, and has never been loaded into a Finder.
//
// It asks the running app over its status socket (see crates/core/src/status_socket.rs) and changes nothing.
import Cocoa
import FinderSync

/// One question to the app. nil if it does not answer: then there are no marks, never wrong ones.
func askOttiliFiles(_ question: [String: Any]) -> [String: Any]? {
    // Inside the sandbox the "home folder" is the extension's own; the socket is in the person's.
    guard let user = getpwuid(getuid()), let home = user.pointee.pw_dir else { return nil }
    let path = Array((String(cString: home) + "/.ottili-files/prod.sock").utf8)

    var address = sockaddr_un()
    address.sun_family = sa_family_t(AF_UNIX)
    guard path.count < MemoryLayout.size(ofValue: address.sun_path) else { return nil }
    withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: path) }

    let line = socket(AF_UNIX, SOCK_STREAM, 0)
    guard line >= 0 else { return nil }
    defer { close(line) }
    var patience = timeval(tv_sec: 0, tv_usec: 500_000)
    setsockopt(line, SOL_SOCKET, SO_RCVTIMEO, &patience, socklen_t(MemoryLayout<timeval>.size))
    setsockopt(line, SOL_SOCKET, SO_SNDTIMEO, &patience, socklen_t(MemoryLayout<timeval>.size))
    let connected = withUnsafePointer(to: &address) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(line, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
    }
    guard connected == 0, var data = try? JSONSerialization.data(withJSONObject: question) else { return nil }
    data.append(0x0A)
    let sent = data.withUnsafeBytes { write(line, $0.baseAddress, $0.count) }
    guard sent == data.count else { return nil }

    var answer = Data()
    var buffer = [UInt8](repeating: 0, count: 65536)
    while answer.last != 0x0A {
        let count = read(line, &buffer, buffer.count)
        if count <= 0 { return nil }
        answer.append(buffer, count: count)
    }
    return (try? JSONSerialization.jsonObject(with: answer)) as? [String: Any]
}

private func states(_ urls: [URL]) -> [[String: Any]] {
    let answer = askOttiliFiles(["paths": urls.map { $0.path }])
    guard let files = answer?["files"] as? [[String: Any]], files.count == urls.count else { return [] }
    return files
}

private func badge(_ color: NSColor, _ draw: @escaping () -> Void) -> NSImage {
    return NSImage(size: NSSize(width: 64, height: 64), flipped: false) { rect in
        color.setFill()
        NSBezierPath(ovalIn: rect.insetBy(dx: 2, dy: 2)).fill()
        NSColor.white.setStroke()
        draw()
        return true
    }
}

private func stroke(_ points: [[NSPoint]]) {
    for part in points {
        let line = NSBezierPath()
        line.lineWidth = 7
        line.lineCapStyle = .round
        line.lineJoinStyle = .round
        line.move(to: part[0])
        part.dropFirst().forEach { line.line(to: $0) }
        line.stroke()
    }
}

@objc(FinderSync)
class FinderSync: FIFinderSync {
    /// What is on screen, to draw a mark again when it changed.
    private var shown: [URL: String] = [:]
    private var words: [String: String] = [:]
    private var timer: Timer?

    override init() {
        super.init()
        let marks = FIFinderSyncController.default()
        marks.setBadgeImage(badge(.systemGreen) { stroke([[NSPoint(x: 18, y: 32), NSPoint(x: 28, y: 22), NSPoint(x: 46, y: 42)]]) }, label: "OK", forBadgeIdentifier: "synced")
        marks.setBadgeImage(badge(.systemPurple) { stroke([[NSPoint(x: 32, y: 18), NSPoint(x: 32, y: 44)], [NSPoint(x: 22, y: 36), NSPoint(x: 32, y: 46), NSPoint(x: 42, y: 36)]]) }, label: "…", forBadgeIdentifier: "syncing")
        marks.setBadgeImage(badge(.systemRed) { stroke([[NSPoint(x: 32, y: 46), NSPoint(x: 32, y: 28)], [NSPoint(x: 32, y: 17), NSPoint(x: 32, y: 18)]]) }, label: "!", forBadgeIdentifier: "problem")
        marks.setBadgeImage(badge(.systemGray) { stroke([[NSPoint(x: 18, y: 32), NSPoint(x: 46, y: 32)]]) }, label: "–", forBadgeIdentifier: "excluded")
        refresh()
        timer = Timer.scheduledTimer(withTimeInterval: 3, repeats: true) { [weak self] _ in self?.refresh() }
    }

    private func refresh() {
        let answer = askOttiliFiles(["roots": true])
        let roots = (answer?["roots"] as? [String]) ?? []
        words = (answer?["words"] as? [String: String]) ?? words
        FIFinderSyncController.default().directoryURLs = Set(roots.map { URL(fileURLWithPath: $0, isDirectory: true) })

        let urls = Array(shown.keys)
        for start in stride(from: 0, to: urls.count, by: 500) {
            let part = Array(urls[start..<min(start + 500, urls.count)])
            for (url, now) in zip(part, states(part)) {
                let state = (now["state"] as? String) ?? "none"
                if shown[url] != state { mark(url, state) }
            }
        }
    }

    private func mark(_ url: URL, _ state: String) {
        shown[url] = state
        FIFinderSyncController.default().setBadgeIdentifier(state == "none" ? "" : state, for: url)
    }

    override func requestBadgeIdentifier(for url: URL) {
        if shown.count > 3000 { shown.removeAll() }
        mark(url, (states([url]).first?["state"] as? String) ?? "none")
    }

    private func selectedLink() -> URL? {
        guard let items = FIFinderSyncController.default().selectedItemURLs(), items.count == 1,
              let link = states(items).first?["url"] as? String else { return nil }
        return URL(string: link)
    }

    override func menu(for kind: FIMenuKind) -> NSMenu? {
        guard kind == .contextualMenuForItems, selectedLink() != nil else { return nil }
        let menu = NSMenu(title: "Ottili Files")
        menu.addItem(withTitle: words["open"] ?? "Open in Ottili Files", action: #selector(openInBrowser(_:)), keyEquivalent: "")
        menu.addItem(withTitle: words["copy"] ?? "Copy link", action: #selector(copyLink(_:)), keyEquivalent: "")
        return menu
    }

    @objc func openInBrowser(_ sender: AnyObject?) {
        if let link = selectedLink() { NSWorkspace.shared.open(link) }
    }

    @objc func copyLink(_ sender: AnyObject?) {
        guard let link = selectedLink() else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(link.absoluteString, forType: .string)
    }
}
