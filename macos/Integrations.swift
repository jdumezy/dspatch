import SwiftUI

struct AgentReport: Decodable, Sendable {
    struct Agent: Decodable, Identifiable {
        let id, path, state: String
        let error: String?

        var name: String {
            switch id {
            case "claude": "Claude Code"
            case "gemini": "Gemini & Antigravity"
            case "mistral": "Mistral Vibe"
            default: id.capitalized
            }
        }
    }
    let agents: [Agent]
    let scheduler: String
}

actor AgentManager {
    let executable: URL?

    init(executable: URL? = Bundle.main.url(forAuxiliaryExecutable: "dspatch-cli")) {
        self.executable = executable
    }

    private func run(_ arguments: [String]) throws -> Data {
        guard let executable else { throw ConnectionError.message("The bundled CLI is missing.") }
        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = pipe
        try process.run()
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        if process.terminationStatus != 0 && arguments.first != "doctor" {
            throw ConnectionError.message(String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines))
        }
        return data
    }

    func report(_ agent: AgentReport.Agent? = nil, remove: Bool = false) throws -> AgentReport {
        if let agent {
            _ = try run([remove ? "uninstall" : "install", agent.id])
        }
        return try JSONDecoder().decode(AgentReport.self, from: run(["doctor", "--json"]))
    }
}

struct Integrations: View {
    let manager: AgentManager
    @State private var report: AgentReport?
    @State private var busy = false
    @State private var error: String?

    private func refresh(_ agent: AgentReport.Agent? = nil, remove: Bool = false) async {
        busy = true
        defer { busy = false }
        do {
            report = try await manager.report(agent, remove: remove)
            error = nil
        } catch { self.error = error.localizedDescription }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Divider()
            Text("Add instructions to use dspatch for builds, tests and benchmarks. Start a new agent session after changes.")
                .fixedSize(horizontal: false, vertical: true)
            if let report {
                ForEach(report.agents) { agent in
                    HStack {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(agent.name).fontWeight(.medium)
                            Text((agent.path as NSString).abbreviatingWithTildeInPath)
                                .lineLimit(1).truncationMode(.middle).font(.caption).foregroundStyle(.secondary)
                                .help(agent.path)
                        }
                        Spacer(minLength: 4)
                        if let issue = agent.error {
                            Label("Check file", systemImage: "exclamationmark.triangle")
                                .font(.caption).foregroundStyle(.orange).help(issue)
                        } else {
                            if agent.state != "missing" {
                                Button("Remove") { Task { await refresh(agent, remove: true) } }
                            }
                            if agent.state != "installed" {
                                Button(agent.state == "missing" ? "Install" : "Update") {
                                    Task { await refresh(agent) }
                                }.buttonStyle(.glass)
                            }
                        }
                    }
                }
            }
            if let error { Text(error).font(.caption).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true) }
            Divider()
            HStack {
                Text("Scheduler · \(report?.scheduler.capitalized ?? "Checking")").font(.caption).foregroundStyle(.secondary)
                Spacer()
                if busy { ProgressView().controlSize(.small) }
                Button("Refresh") { Task { await refresh() } }
            }
        }
        .controlSize(.small).disabled(busy)
        .task { await refresh() }
    }
}
