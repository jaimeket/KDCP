import AVFoundation
import Foundation
let sem = DispatchSemaphore(value: 0)
Task {
    for path in CommandLine.arguments.dropFirst() {
        let asset = AVURLAsset(url: URL(fileURLWithPath: path))
        do {
            let playable = try await asset.load(.isPlayable)
            let tracks = try await asset.load(.tracks)
            let dur = try await asset.load(.duration).seconds
            var desc: [String] = []
            for t in tracks {
                let fds = try await t.load(.formatDescriptions)
                for fd in fds {
                    let sub = CMFormatDescriptionGetMediaSubType(fd)
                    let code = String(format: "%c%c%c%c", (sub >> 24) & 255, (sub >> 16) & 255, (sub >> 8) & 255, sub & 255)
                    var extra = ""
                    if let ex = CMFormatDescriptionGetExtensions(fd) as? [String: Any] {
                        if let p = ex["CVImageBufferColorPrimaries"] { extra += " prim=\(p)" }
                        if let p = ex["CVImageBufferTransferFunction"] { extra += " trc=\(p)" }
                        if ex["MasteringDisplayColorVolume"] != nil { extra += " mdcv" }
                        if ex["ContentLightLevelInfo"] != nil { extra += " clli" }
                    }
                    desc.append("\(t.mediaType.rawValue):\(code)\(extra)")
                }
            }
            print("\((path as NSString).lastPathComponent): playable=\(playable) duration=\(String(format: "%.3f", dur)) tracks=[\(desc.joined(separator: ", "))]")
        } catch {
            print("\((path as NSString).lastPathComponent): ERROR \(error.localizedDescription)")
        }
    }
    sem.signal()
}
sem.wait()
