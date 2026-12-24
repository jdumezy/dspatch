import Foundation
import IOKit

struct ActivitySample: Sendable {
    let time: Double
    let cores: [Double]
    let gpu: Double?
    let memory: Double?
    let compressed: Double?
    let swap: Double?
    let disk: Rates
    let network: Rates

    var cpu: Double? { cores.isEmpty ? nil : cores.reduce(0, +) / Double(cores.count) }
}

struct Rates: Sendable {
    var incoming: Double?
    var outgoing: Double?
}

struct Worker: Identifiable, Sendable {
    let id: Int32
    let name: String
    let cpu: Double?
    let memory: Double
}

private struct Counters {
    var input: UInt64 = 0
    var output: UInt64 = 0

    func rate(since old: Self?, interval: Double) -> Rates {
        guard let old, interval > 0 else { return Rates() }
        return Rates(incoming: input < old.input ? nil : Double(input - old.input) / interval,
                     outgoing: output < old.output ? nil : Double(output - old.output) / interval)
    }
}

private func property(_ node: io_object_t, _ name: String) -> Any? {
    IORegistryEntryCreateCFProperty(node, name as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue()
}

private func visit(_ iterator: io_iterator_t, _ body: (io_object_t) -> Void) {
    defer { IOObjectRelease(iterator) }
    while true {
        let node = IOIteratorNext(iterator)
        if node == 0 { return }
        body(node)
        IOObjectRelease(node)
    }
}

private func services(_ name: String, _ body: (io_object_t) -> Void) {
    var iterator: io_iterator_t = 0
    if IOServiceGetMatchingServices(kIOMainPortDefault, IOServiceMatching(name), &iterator) == KERN_SUCCESS {
        visit(iterator, body)
    }
}

private func hardwareName(_ key: String) -> String? {
    var length = 128
    var bytes = [UInt8](repeating: 0, count: length)
    guard sysctlbyname(key, &bytes, &length, nil, 0) == 0 else { return nil }
    return String(decoding: bytes.prefix(while: { $0 != 0 }), as: UTF8.self)
}

struct Hardware: Sendable {
    let chip = hardwareName("machdep.cpu.brand_string") ?? "Mac"
    let memory = Double(ProcessInfo.processInfo.physicalMemory)
    let labels: [Int: String]

    init() {
        var result: [Int: String] = [:]
        let top = hardwareName("hw.perflevel0.name")
        let root = IORegistryEntryFromPath(kIOMainPortDefault, "IODeviceTree:/cpus")
        if root != 0 {
            defer { IOObjectRelease(root) }
            var children: io_iterator_t = 0
            if IORegistryEntryGetChildIterator(root, "IODeviceTree", &children) == KERN_SUCCESS {
                visit(children) { node in
                    guard let id = property(node, "logical-cpu-id") as? Int,
                          let kind = (property(node, "cluster-type") as? Data)?.first else { return }
                    switch UnicodeScalar(kind) {
                    case "E": result[id] = "Efficiency"
                    case "M": result[id] = top == "Super" ? "Performance" : "Mid"
                    case "P": result[id] = top == "Super" ? "Super" : "Performance"
                    default: break
                    }
                }
            }
        }
        labels = result
    }
}

struct SystemMeter {
    private var ticks: [UInt32] = []
    private var previousDisk: Counters?
    private var previousNetwork: Counters?
    private var previousTime = 0.0
    private var processes: [Int32: (birth: UInt64, ticks: UInt64)] = [:]
    private let tickSeconds: Double = {
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        return Double(tb.numer) / Double(tb.denom) / 1e9
    }()

    private mutating func cores() -> [Double] {
        let host = mach_host_self()
        defer { mach_port_deallocate(mach_task_self_, host) }
        var count: natural_t = 0
        var info: processor_info_array_t?
        var size: mach_msg_type_number_t = 0
        guard host_processor_info(host, PROCESSOR_CPU_LOAD_INFO, &count, &info, &size) == KERN_SUCCESS,
              let info else { return [] }
        defer {
            vm_deallocate(mach_task_self_, vm_address_t(UInt(bitPattern: info)), vm_size_t(Int(size) * MemoryLayout<integer_t>.stride))
        }
        let current = UnsafeBufferPointer(start: info, count: Int(size)).map { UInt32(bitPattern: $0) }
        defer { ticks = current }
        guard ticks.count == current.count else { return [] }
        return (0..<Int(count)).map { core in
            let start = core * Int(CPU_STATE_MAX)
            var total = 0.0, idle = 0.0
            for i in start..<(start + Int(CPU_STATE_MAX)) {
                let elapsed = Double(current[i] &- ticks[i])
                total += elapsed
                if i == start + Int(CPU_STATE_IDLE) { idle = elapsed }
            }
            return total == 0 ? 0 : (total - idle) / total
        }
    }

    private func gpu() -> Double? {
        var load: Double?
        services("IOAccelerator") { node in
            if let stats = property(node, "PerformanceStatistics") as? NSDictionary,
               let value = stats["Device Utilization %"] as? NSNumber {
                load = max(load ?? 0, min(1, value.doubleValue / 100))
            }
        }
        return load
    }

    private func storage() -> Counters? {
        var total = Counters(), found = false
        services("IOBlockStorageDriver") { node in
            if let stats = property(node, "Statistics") as? NSDictionary,
               let read = stats["Bytes (Read)"] as? NSNumber,
               let write = stats["Bytes (Write)"] as? NSNumber {
                total.input &+= read.uint64Value
                total.output &+= write.uint64Value
                found = true
            }
        }
        return found ? total : nil
    }

    private func network() -> Counters? {
        var mib: [Int32] = [CTL_NET, PF_ROUTE, 0, 0, NET_RT_IFLIST2, 0]
        var length = 0
        guard sysctl(&mib, 6, nil, &length, nil, 0) == 0 else { return nil }
        var data = [UInt8](repeating: 0, count: length)
        guard sysctl(&mib, 6, &data, &length, nil, 0) == 0 else { return nil }
        return data.withUnsafeBytes { bytes in
            var sum = Counters(), offset = 0
            while offset + MemoryLayout<if_msghdr2>.size <= length {
                let h = bytes.loadUnaligned(fromByteOffset: offset, as: if_msghdr2.self)
                guard h.ifm_msglen > 0 else { break }
                offset += Int(h.ifm_msglen)
                guard h.ifm_type == RTM_IFINFO2, h.ifm_data.ifi_type == IFT_ETHER else { continue }
                sum.input &+= h.ifm_data.ifi_ibytes
                sum.output &+= h.ifm_data.ifi_obytes
            }
            return sum
        }
    }

    private func memory() -> (Double?, Double?) {
        let host = mach_host_self()
        defer { mach_port_deallocate(mach_task_self_, host) }
        var vm = vm_statistics64()
        var count = mach_msg_type_number_t(MemoryLayout.size(ofValue: vm) / MemoryLayout<integer_t>.stride)
        let result = withUnsafeMutablePointer(to: &vm) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                host_statistics64(host, HOST_VM_INFO64, $0, &count)
            }
        }
        guard result == KERN_SUCCESS else { return (nil, nil) }
        let page = Double(getpagesize())
        let compressed = Double(vm.compressor_page_count) * page
        let used = Double(vm.internal_page_count) - Double(vm.purgeable_count) + Double(vm.wire_count)
        return (max(0, used) * page + compressed, compressed)
    }

    private mutating func workers(_ jobs: [Snapshot.Job], interval: Double) -> [Int: [Worker]] {
        var next: [Int32: (birth: UInt64, ticks: UInt64)] = [:]
        var result: [Int: [Worker]] = [:]
        for job in jobs {
            guard let pgid = job.pgid, pgid > 1 else { continue }
            let group = UInt32(pgid)
            let bytes = proc_listpids(UInt32(PROC_PGRP_ONLY), group, nil, 0)
            guard bytes > 0 else { continue }
            var ids = [Int32](repeating: 0, count: Int(bytes) / 4 + 16)
            let count = proc_listpids(UInt32(PROC_PGRP_ONLY), group, &ids, Int32(ids.count * 4)) / 4
            for id in ids.prefix(max(0, Int(count))) where id > 0 {
                var info = proc_taskallinfo()
                let size = Int32(MemoryLayout.size(ofValue: info))
                guard proc_pidinfo(id, PROC_PIDTASKALLINFO, 0, &info, size) == size,
                      info.pbsd.pbi_pgid == group else { continue }
                let birth = info.pbsd.pbi_start_tvsec * 1_000_000 + info.pbsd.pbi_start_tvusec
                let time = info.ptinfo.pti_total_user + info.ptinfo.pti_total_system
                var cpu: Double?
                if let old = processes[id], old.birth == birth, time >= old.ticks, interval > 0 {
                    cpu = Double(time - old.ticks) * tickSeconds / interval
                }
                next[id] = (birth, time)
                let name = withUnsafeBytes(of: info.pbsd.pbi_name) {
                    String(decoding: $0.prefix(while: { $0 != 0 }), as: UTF8.self)
                }
                let worker = Worker(id: id, name: name.isEmpty ? job.name : name, cpu: cpu,
                                    memory: Double(info.ptinfo.pti_resident_size))
                result[job.id, default: []].append(worker)
            }
        }
        processes = next
        return result
    }

    mutating func read(_ jobs: [Snapshot.Job]) -> (ActivitySample, [Int: [Worker]]) {
        let now = ProcessInfo.processInfo.systemUptime
        let interval = now - previousTime
        let disk = storage(), net = network()
        let (used, compressed) = memory()
        var swap = xsw_usage()
        var length = MemoryLayout.size(ofValue: swap)
        let swapOK = sysctlbyname("vm.swapusage", &swap, &length, nil, 0) == 0
        let sample = ActivitySample(time: now, cores: cores(), gpu: gpu(), memory: used,
            compressed: compressed, swap: swapOK ? Double(swap.xsu_used) : nil,
            disk: disk?.rate(since: previousDisk, interval: interval) ?? Rates(),
            network: net?.rate(since: previousNetwork, interval: interval) ?? Rates())
        previousDisk = disk
        previousNetwork = net
        previousTime = now
        return (sample, workers(jobs, interval: interval))
    }
}
