import SwiftUI

struct Workloads: View {
    let activity: Activity
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var recent = false
    @State private var group = "Agent"
    @State private var expanded: Set<Int> = []

    func sectionKey(_ job: Snapshot.Job) -> String? {
        switch group {
        case "Agent": job.agent
        case "Project": job.project.isEmpty ? nil : job.project
        default: nil
        }
    }

    var body: some View {
        let state = activity.state
        let jobs = recent ? state?.recent ?? [] : (state?.active ?? []) + (state?.waiting ?? [])
        let sections = Dictionary(grouping: jobs, by: sectionKey)
        VStack(spacing: 10) {
            HStack {
                Badge(instrument: .jobs)
                Text("Managed jobs").font(.headline)
                Picker("Jobs", selection: $recent) {
                    Text("Live \(state?.jobs.count ?? 0)").tag(false)
                    Text("Recent").tag(true)
                }.pickerStyle(.segmented).labelsHidden().frame(width: 150)
                Spacer()
                Text("Group by").font(.callout).foregroundStyle(.secondary)
                Picker("Group by", selection: $group) {
                    ForEach(["Agent", "Project", "None"], id: \.self) { Text($0) }
                }.labelsHidden().frame(width: 100)
            }
            if jobs.isEmpty {
                VStack(spacing: 7) {
                    Image(systemName: recent ? "clock" : "terminal").font(.title2)
                    Text(recent ? "No jobs have ended since the scheduler started." : "No managed jobs are running or waiting.")
                    if !recent { Text("dspatch run -- <command>").font(.system(.caption, design: .monospaced)).textSelection(.enabled) }
                }.foregroundStyle(.secondary).frame(maxWidth: .infinity, minHeight: 103)
            } else {
                columns(recent ? "CPU limit" : "Cores / limit", recent ? "RAM limit" : "Resident / limit",
                        recent ? "Ended" : "State", "Duration") {
                    Text("Job")
                }.font(.caption).foregroundStyle(.secondary)
                Divider()
                ForEach(sections.keys.sorted { ($0 ?? "") < ($1 ?? "") }, id: \.self) { key in
                    let members = sections[key] ?? []
                    if group != "None" {
                        HStack(spacing: 6) {
                            Image(systemName: group == "Agent" ? "person.crop.circle.fill" : "folder.fill").symbolRenderingMode(.hierarchical)
                            Text(key ?? (group == "Agent" ? "Unlabeled" : "No project"))
                                .fontWeight(.semibold).italic(key == nil)
                            Text("·  \(members.count)").foregroundStyle(.secondary)
                            Spacer()
                            if !recent && members.count > 1 {
                                let workers = members.flatMap { activity.workers[$0.id] ?? [] }
                                let measured = workers.compactMap(\.cpu)
                                if !workers.isEmpty {
                                    Text("\(measured.isEmpty ? "–" : cores(measured.reduce(0,+))) cores  ·  \(bytesText(workers.map(\.memory).reduce(0,+)))")
                                        .foregroundStyle(.secondary).font(.caption)
                                }
                            }
                        }.font(.callout).foregroundStyle(.secondary)
                    }
                    ForEach(members) { job in
                        jobRow(job)
                    }
                }
                Divider()
                Text(recent ? "Last 32 jobs this scheduler session. Times include process cleanup." :
                     "CPU is measured in cores. Resident memory can count shared pages more than once.")
                    .frame(maxWidth: .infinity, alignment: .leading).font(.caption).foregroundStyle(.secondary)
            }
        }.frame(maxWidth: .infinity)
        .animation(reduced ? nil : .snappy(duration: 0.24), value: recent)
        .animation(reduced ? nil : .snappy(duration: 0.24), value: group)
        .onChange(of: activity.state?.jobs.map(\.id)) { _, ids in expanded.formIntersection(ids ?? []) }
    }

    private func columns<Label: View>(_ cpu: String, _ ram: String, _ status: String, _ duration: String,
                                     @ViewBuilder label: () -> Label) -> some View {
        HStack(spacing: 12) {
            label().frame(maxWidth: .infinity, alignment: .leading)
            Text(cpu).frame(width: 90, alignment: .trailing)
            Text(ram).frame(width: 155, alignment: .trailing)
            HStack(spacing: 5) {
                if ["Running", "Exclusive", "Waiting", "Reserved", "Stopping"].contains(status) {
                    let tint = status == "Running" ? Instrument.memory.tint : status == "Exclusive" ? Instrument.gpu.tint : Instrument.waiting.tint
                    Circle().fill(tint).frame(width: 6, height: 6)
                }
                Text(status)
            }.frame(width: 105, alignment: .trailing)
            Text(duration).frame(width: 68, alignment: .trailing)
        }.lineLimit(1)
    }

    private func cores(_ n: Double?) -> String {
        n.map { String(format: "%.2f", $0) } ?? "–"
    }

    @ViewBuilder private func jobRow(_ job: Snapshot.Job) -> some View {
        let workers = activity.workers[job.id] ?? []
        let used = workers.compactMap(\.cpu)
        let cpu = used.isEmpty ? "–" : cores(used.reduce(0,+))
        let ram = workers.isEmpty ? "–" : bytesText(workers.map(\.memory).reduce(0,+))
        let grant = job.grant
        let duration = Duration.seconds(job.elapsed).formatted(.time(pattern: .minuteSecond))
        let ended = job.ended_ms.map { Date(timeIntervalSince1970: Double($0)/1000).formatted(date: .omitted, time: .shortened) }
        let status = ended ?? (job.state == "running" && job.bench ? "Exclusive" : job.state.capitalized)
        let open = expanded.contains(job.id) && !workers.isEmpty
        let detail = [group == "Agent" ? nil : job.agent, group == "Project" ? nil : job.project,
                      job.bench ? "Benchmark" : nil, grant.gpu ? "GPU" : nil].compactMap { $0 }.filter { !$0.isEmpty }
        Button {
            guard !workers.isEmpty else { return }
            withAnimation(reduced ? nil : .snappy(duration: 0.2)) {
                if open { expanded.remove(job.id) } else { expanded.insert(job.id) }
            }
        } label: {
            columns((recent ? "" : "\(cpu) / ") + "\(grant.cpu)",
                    (recent ? "" : "\(ram) / ") + "\(grant.memory) GiB", status, duration) {
                HStack(spacing: 7) {
                    Image(systemName: "chevron.right").rotationEffect(.degrees(open ? 90 : 0)).font(.caption2.weight(.bold))
                        .frame(width: 11).opacity(workers.isEmpty ? 0 : 1)
                    Text(job.name).fontWeight(.medium)
                    Text(detail.joined(separator: " · ")).foregroundStyle(.secondary).font(.caption)
                }
            }.contentShape(.rect)
        }
        .buttonStyle(.plain)
        .help("#\(job.id) · \(job.name)" + (job.reason.isEmpty ? "" : " · \(job.reason)"))
        if open {
            ForEach(workers.sorted { $0.id < $1.id }) { process in
                columns(cores(process.cpu), bytesText(process.memory), "PID \(process.id)", "") {
                    Text(process.name).padding(.leading, 32)
                }.foregroundStyle(.secondary).font(.callout)
            }
        }
    }
}
