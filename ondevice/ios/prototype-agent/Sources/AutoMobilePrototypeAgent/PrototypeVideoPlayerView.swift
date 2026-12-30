#if canImport(UIKit)
    import AVFoundation
    import SwiftUI
    import UIKit

    /// A `videoPlayer` node (#4078): the picture of a player the `media` module runs, with a poster until
    /// it plays and, unless `controls` is `none`, a play button, the time and a seek bar.
    @MainActor
    struct PrototypeVideoPlayerView: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            if let video = node.video, let id = video.player ?? node.id {
                PrototypeVideoSizing(sized: node.style?.height != nil) {
                    if let media = model.media {
                        PrototypeVideoBody(
                            node: node,
                            model: model,
                            media: media,
                            slot: .init(playerId: id, video: video)
                        )
                        // Another source, or another show, is another node: the old one's player goes.
                        .id(PrototypeVideoIdentity(
                            show: model.showRevision, row: node.repeatIdentity, id: id, video: video
                        ))
                    } else { Color.black }
                }
            }
        }
    }

    private struct PrototypeVideoIdentity: Hashable {
        let show: Int
        let row: String?
        let id: String
        let video: PrototypeVideoNode

        func hash(into hasher: inout Hasher) {
            hasher.combine(show)
            hasher.combine(row)
            hasher.combine(id)
        }
    }

    /// 16:9 across the width unless the spec gives a height.
    private struct PrototypeVideoSizing<Content: View>: View {
        let sized: Bool
        @ViewBuilder let content: Content

        var body: some View {
            if sized { content.frame(maxWidth: .infinity, maxHeight: .infinity) }
            else { content.aspectRatio(16 / 9, contentMode: .fit).frame(maxWidth: .infinity) }
        }
    }

    @MainActor
    private struct PrototypeVideoBody: View {
        let node: PrototypeNode
        let model: PrototypeModel
        let media: PrototypeMediaModule
        @State var slot: PrototypeVideoSlot

        private var tag: String { node.testTag ?? node.id ?? slot.playerId }

        var body: some View {
            let picture = slot.picture
            ZStack {
                Color.black
                PrototypeVideoSurface(slot: slot, media: media, gravity: gravity)
                if !picture.started, let id = slot.video.poster, let image = model.assets[id] { poster(image) }
                if let note = picture.note {
                    Text("Video unavailable: \(note)")
                        .font(.caption)
                        .foregroundColor(.white)
                        .padding(16)
                        .accessibilityIdentifier("\(tag)/error")
                }
            }
            .overlay(alignment: .bottom) {
                if picture.note == nil {
                    VStack(spacing: 0) {
                        if let caption = picture.caption { PrototypeVideoCaption(text: caption, tag: tag) }
                        if slot.video.controls != "none" {
                            PrototypeVideoControls(
                                slot: slot, media: media, tag: tag,
                                platform: model.spec?.theme?.drawsPlatformInputs == true,
                                fullscreen: slot.video.fullscreen ? false : nil
                            )
                        }
                    }
                }
            }
            .clipped()
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
                guard slot.video.autoplay == .whenVisible else { return }
                let window = CGRect(origin: .zero, size: model.windowSize)
                media.visible(slot, PrototypeVideoNode.shownFraction(frame, in: window), top: frame.minY)
            }
            .onAppear {
                slot.tag = tag
                media.enter(slot)
            }
            .onDisappear { media.leave(slot) }
            .modifier(PrototypeVideoPosition(slot: slot, media: media, model: model))
        }

        private var gravity: AVLayerVideoGravity {
            switch node.contentScale {
            case "crop": .resizeAspectFill
            case "fill": .resize
            default: .resizeAspect
            }
        }

        @ViewBuilder
        private func poster(_ image: UIImage) -> some View {
            let picture = Image(uiImage: image).resizable()
            switch node.contentScale {
            case "crop": Color.clear.overlay { picture.aspectRatio(contentMode: .fill) }.clipped()
            case "fill": picture
            default: picture.aspectRatio(contentMode: .fit)
            }
        }
    }

    /// A player over everything the prototype draws, with the built-in controls whatever the node says of
    /// its own: the spec's buttons are under it. The last button puts it back in its place.
    @MainActor
    struct PrototypeFullscreenVideo: View {
        let slot: PrototypeVideoSlot
        let media: PrototypeMediaModule
        let model: PrototypeModel

        private var tag: String { slot.tag ?? slot.playerId }

        var body: some View {
            let picture = slot.picture
            ZStack {
                // Nothing under the picture hears a touch.
                Color.black
                    .contentShape(Rectangle())
                    .onTapGesture { model.consumeDeadTap() }
                    .accessibilityHidden(true)
                PrototypeVideoSurface(slot: slot, media: media, gravity: .resizeAspect, full: true)
                    .id(ObjectIdentifier(slot))
                if !picture.started, let id = slot.video.poster, let image = model.assets[id] {
                    Image(uiImage: image).resizable().aspectRatio(contentMode: .fit)
                }
            }
            .overlay(alignment: .bottom) {
                VStack(spacing: 0) {
                    if let caption = picture.caption { PrototypeVideoCaption(text: caption, tag: tag) }
                    PrototypeVideoControls(
                        slot: slot, media: media, tag: tag,
                        platform: model.spec?.theme?.drawsPlatformInputs == true, fullscreen: true
                    )
                }
                .padding(.bottom, model.safeInsets.bottom)
                .padding(.leading, model.safeInsets.left)
                .padding(.trailing, model.safeInsets.right)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("\(tag)/fullscreenVideo")
            .statusBarHidden()
            .persistentSystemOverlays(.hidden)
        }
    }

    @MainActor
    private struct PrototypeVideoSurface: UIViewRepresentable {
        let slot: PrototypeVideoSlot
        let media: PrototypeMediaModule
        let gravity: AVLayerVideoGravity
        /// The full-screen layer's view rather than the node's own.
        var full = false

        func makeCoordinator() -> Coordinator { Coordinator(slot: slot, media: media, full: full) }

        func makeUIView(context _: Context) -> PrototypeVideoSurfaceView {
            let view = PrototypeVideoSurfaceView()
            view.isUserInteractionEnabled = false
            if full { media.drawFull(slot, view) } else { media.draw(slot, view) }
            return view
        }

        func updateUIView(_ view: PrototypeVideoSurfaceView, context _: Context) {
            view.playerLayer?.videoGravity = gravity
        }

        /// The view is gone even where `onDisappear` never came, as when the whole window goes.
        static func dismantleUIView(_: PrototypeVideoSurfaceView, coordinator: Coordinator) {
            guard !coordinator.full else { return coordinator.media.drawFull(coordinator.slot, nil) }
            coordinator.media.leave(coordinator.slot)
            coordinator.media.draw(coordinator.slot, nil)
        }

        @MainActor
        final class Coordinator {
            let slot: PrototypeVideoSlot
            let media: PrototypeMediaModule
            let full: Bool

            init(slot: PrototypeVideoSlot, media: PrototypeMediaModule, full: Bool) {
                self.slot = slot
                self.media = media
                self.full = full
            }
        }
    }

    private struct PrototypeVideoCaption: View {
        let text: String
        let tag: String

        var body: some View {
            Text(text)
                .font(.callout)
                .multilineTextAlignment(.center)
                .foregroundColor(.white)
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(Color.black.opacity(0.75))
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .accessibilityIdentifier("\(tag)/caption")
        }
    }

    @MainActor
    private struct PrototypeVideoControls: View {
        let slot: PrototypeVideoSlot
        let media: PrototypeMediaModule
        let tag: String
        let platform: Bool
        /// Whether the picture fills the window; nil leaves the button for it out.
        let fullscreen: Bool?
        /// Where a finger holds the bar; the player seeks once, when it lets go.
        @State private var dragged: Double?

        private var picture: PrototypeVideoPicture { slot.picture }
        private var captions: [JSONValue] { slot.video.captions }

        var body: some View {
            let end = max(0, picture.durationMs)
            let position = dragged ?? Double(min(max(0, picture.positionMs), end))
            HStack(spacing: 12) {
                Button { media.toggle(slot) } label: {
                    Image(systemName: picture.playing ? "pause.fill" : "play.fill").frame(width: 44, height: 44)
                }
                .accessibilityLabel(picture.playing ? "Pause" : "Play")
                .accessibilityIdentifier("\(tag)/play")
                Text("\(PrototypeVideoNode.time(Int(position))) / \(PrototypeVideoNode.time(end))")
                    .font(.caption.monospacedDigit())
                    .accessibilityIdentifier("\(tag)/time")
                Slider(value: Binding(get: { position }, set: { dragged = $0 }), in: 0 ... Double(max(
                    1,
                    end
                ))) { editing in
                    guard !editing, let target = dragged else { return }
                    media.seek(slot, to: Int(target))
                    dragged = nil
                }
                .disabled(end == 0)
                .accessibilityLabel("Position")
                .accessibilityIdentifier("\(tag)/seek")
                if !captions.isEmpty { captionsButton }
                if slot.video.pictureInPicture, media.hasPictureInPicture { smallWindowButton }
                if let fullscreen { fullscreenButton(fullscreen) }
            }
            .padding(.trailing, 12)
            .foregroundColor(.white)
            .tint(.white)
            .modifier(PrototypeVideoControlsSurface(platform: platform))
        }

        private func fullscreenButton(_ full: Bool) -> some View {
            Button { media.toggleFullscreen(slot) } label: {
                Image(systemName: full
                    ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
                    .frame(width: 44, height: 44)
            }
            .accessibilityLabel(full ? "Exit full screen" : "Full screen")
            .accessibilityIdentifier("\(tag)/fullscreen")
        }

        private var smallWindowButton: some View {
            Button { media.startPictureInPicture(slot) } label: {
                Image(systemName: "pip.enter").frame(width: 44, height: 44)
            }
            .accessibilityLabel("Picture in picture")
            .accessibilityIdentifier("\(tag)/pictureInPicture")
        }

        /// Goes through the caption tracks and off.
        private var captionsButton: some View {
            let on = captions.compactMap(\.objectFields).first {
                $0["id"]?.stringValue?.utf16.elementsEqual(picture.captionTrack.utf16) == true
            }
            return Button { media.nextCaptions(slot) } label: {
                Image(systemName: on == nil ? "captions.bubble" : "captions.bubble.fill").frame(width: 44, height: 44)
            }
            .accessibilityLabel("Captions: \(on?["label"]?.stringValue ?? "off")")
            .accessibilityIdentifier("\(tag)/captions")
        }
    }

    /// A strip across the picture, or a dark floating capsule as the system's player has.
    private struct PrototypeVideoControlsSurface: ViewModifier {
        let platform: Bool

        func body(content: Content) -> some View {
            if !platform {
                content.background(Color.black.opacity(0.5))
            } else if #available(iOS 26, *) {
                // Tinted, so that the white controls stay readable on a bright picture.
                content.glassEffect(.regular.tint(.black.opacity(0.5)), in: Capsule())
                    .environment(\.colorScheme, .dark).padding(10)
            } else {
                content.background(Capsule().fill(.thinMaterial)).environment(\.colorScheme, .dark).padding(10)
            }
        }
    }

    /// Mirrors the player's position into `positionKey`, and seeks to a value written there.
    @MainActor
    private struct PrototypeVideoPosition: ViewModifier {
        let slot: PrototypeVideoSlot
        let media: PrototypeMediaModule
        let model: PrototypeModel
        @State private var mirror: PrototypePositionMirror?

        private var value: Double? { slot.video.positionKey.flatMap { model.state[$0]?.numberValue } }

        func body(content: Content) -> some View {
            if let key = slot.video.positionKey, let value {
                content
                    .task(id: value) {
                        guard mirror?.changed(value) == true else { return write(key) }
                        try? await Task.sleep(for: .milliseconds(PrototypePositionMirror.restMs))
                        guard !Task.isCancelled else { return }
                        media.seek(slot, to: Int(value))
                        mirror?.rested(value)
                    }
                    .onChange(of: slot.picture.positionMs) { write(key) }
                    .onAppear { if mirror == nil { mirror = PrototypePositionMirror(value) } }
            } else { content }
        }

        private func write(_ key: String) {
            if let position = mirror?.write(slot.picture.positionMs) { model.mirrorMediaPosition(key, position) }
        }
    }
#endif
