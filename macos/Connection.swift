import Foundation
import Darwin

struct Snapshot: Decodable, Sendable {
    struct Machine: Decodable { let cpu, memory: Int }
    struct Limits: Decodable {
        let profile: String
        let cpu, memory, jobs, gpu: Int
    }
    struct Timer: Decodable {
        let restore: Limits
        let until_ms: Int
    }
    struct Policy: Decodable {
        let temporary: Timer?
        let custom: Limits?
        let profile: String
        let cpu, memory, jobs, gpu, settle, timeout: Int
        let paused, boost, pressure_guard: Bool
    }
    struct Job: Decodable, Identifiable {
        struct Grant: Decodable {
            let cpu, memory, timeout: Int
            let gpu, boost: Bool
        }
        let id, elapsed: Int
        let pgid: Int32?
        let ended_ms: Int?
        let grant: Grant
        let state, name, project, reason, priority: String
        let agent: String?
        let bench: Bool
    }
    let policy: Policy
    let available: Limits
    let machine: Machine
    let jobs: [Job]
    let recent: [Job]?
    let pressure, version: String

    var active: [Job] { jobs.filter { $0.state != "waiting" } }
    var waiting: [Job] { jobs.filter { $0.state == "waiting" } }
}

enum ConnectionError: LocalizedError {
    case message(String)
    var errorDescription: String? {
        switch self { case .message(let text): return text }
    }
}

enum Operation: Sendable {
    case status
    case monitor
    case set(String, Int)
    case toggle(String, Bool)
    case preset(String)
    case timed(String, Int)
    case restore
    case cancel(Int)

    var payload: [String: Any] {
        let patch: [String: Any]
        switch self {
        case .monitor: return ["op": "monitor"]
        case .status: return ["op": "status"]
        case .set(let key, let value): patch = [key: value]
        case .toggle(let key, let value): patch = [key: value]
        case .preset(let value): patch = ["profile": value]
        case .timed(let name, let seconds): patch = ["profile": name, "duration": seconds]
        case .restore: patch = ["restore": true]
        case .cancel(let id): return ["op": "cancel", "id": id]
        }
        return ["op": "update", "patch": patch]
    }
}

// Retries apply only to connection setup.
actor Connection {
    private func openStream() throws -> FileHandle {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let home = ProcessInfo.processInfo.environment["DSPATCH_HOME"]
            ?? NSHomeDirectory() + "/.dspatch"
        let path = (home + "/service.sock").utf8CString
        guard path.count <= MemoryLayout.size(ofValue: address.sun_path) else {
            throw ConnectionError.message("The scheduler socket path is too long.")
        }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: path.map { UInt8(bitPattern: $0) }) }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(.EMFILE) }
        let stream = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var noPipe: Int32 = 1
        var timeout = timeval(tv_sec: 3, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noPipe, socklen_t(MemoryLayout<Int32>.size))
        for option in [SO_RCVTIMEO, SO_SNDTIMEO] {
            setsockopt(fd, SOL_SOCKET, option, &timeout, socklen_t(MemoryLayout<timeval>.size))
        }
        let length = socklen_t(MemoryLayout<sockaddr_un>.size)
        let result = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.connect(fd, $0, length) }
        }
        if result != 0 { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        return stream
    }

    private func startService() throws {
        guard let executable = Bundle.main.url(forAuxiliaryExecutable: "dspatch-cli") else {
            throw ConnectionError.message("The bundled dspatch CLI is missing.")
        }
        let process = Process()
        process.executableURL = executable
        process.arguments = ["status"]
        process.standardOutput = FileHandle.nullDevice
        let errors = Pipe()
        process.standardError = errors
        try process.run()
        process.waitUntilExit()
        if process.terminationStatus != 0 {
            let data = errors.fileHandleForReading.readDataToEndOfFile()
            throw ConnectionError.message(String(decoding: data, as: UTF8.self))
        }
    }

    func send(_ operation: Operation) throws -> Snapshot {
        let stream: FileHandle
        do {
            stream = try openStream()
        } catch let error as POSIXError where [.ENOENT, .ECONNREFUSED].contains(error.code) {
            try startService()
            stream = try openStream()
        }
        defer { try? stream.close() }
        var data = try JSONSerialization.data(withJSONObject: operation.payload)
        data.append(10)
        try stream.write(contentsOf: data)
        var reply = Data()
        while reply.last != 10, reply.count < 2_000_000 {
            guard let part = try stream.read(upToCount: 8192), !part.isEmpty else { break }
            reply.append(part)
        }
        if let message = (try? JSONSerialization.jsonObject(with: reply) as? [String: Any])?["error"] as? String {
            throw ConnectionError.message(message)
        }
        return try JSONDecoder().decode(Snapshot.self, from: reply)
    }
}
