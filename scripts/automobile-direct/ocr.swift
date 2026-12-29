// The text on a screenshot, read by Apple's Vision and not by simee (scripts/automobile-direct/ios.py):
// for each image path on stdin, one line of JSON: [[text, x, y, width, height], ...] in the image's
// pixels from its top left.
import AppKit
import Vision

while let path = readLine() {
    var found: [[Any]] = []
    if let image = NSImage(contentsOfFile: path)?.cgImage(forProposedRect: nil, context: nil, hints: nil) {
        let request = VNRecognizeTextRequest()
        request.usesLanguageCorrection = false
        try? VNImageRequestHandler(cgImage: image).perform([request])
        let (w, h) = (Double(image.width), Double(image.height))
        for line in request.results ?? [] {
            guard let text = line.topCandidates(1).first?.string else { continue }
            let box = line.boundingBox
            found.append([text, box.minX * w, (1 - box.maxY) * h, box.width * w, box.height * h])
        }
    }
    print(String(data: try JSONSerialization.data(withJSONObject: found), encoding: .utf8) ?? "[]")
    fflush(stdout)
}
