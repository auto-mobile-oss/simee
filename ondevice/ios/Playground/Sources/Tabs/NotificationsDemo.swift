import AutoMobileSDK
import Intents
import Observation
import SwiftUI
import UIKit
import UserNotifications

/// Posts the notifications of `NotificationsDemo` and keeps what came back from them: the last text
/// a Reply sent and the last one tapped.
@MainActor
@Observable
final class NotificationFixture: NSObject, UNUserNotificationCenterDelegate {
    enum Kind: String, CaseIterable {
        case plain
        case message
    }

    static let shared = NotificationFixture()
    private static let category = "playground_message"
    private static let replyAction = "playground_reply"

    private(set) var posted = "none"
    private(set) var reply = "none"
    private(set) var opened = "none"

    /// Takes what is done with the app's notifications from here on.
    func listen() {
        let reply = UNTextInputNotificationAction(
            identifier: Self.replyAction,
            title: "Reply",
            options: [],
            textInputButtonTitle: "Send",
            textInputPlaceholder: "Message"
        )
        let center = UNUserNotificationCenter.current()
        center.delegate = self
        center.setNotificationCategories([
            UNNotificationCategory(identifier: Self.category, actions: [reply], intentIdentifiers: []),
        ])
    }

    /// Asks for permission the first time, as an app does, and posts `kind` at once.
    func post(_ kind: Kind) async {
        let center = UNUserNotificationCenter.current()
        do {
            guard try await center.requestAuthorization(options: [.alert, .sound]) else {
                posted = "not allowed"
                return
            }
            let content = switch kind {
            case .plain: Self.content(title: "Build finished", body: "All checks passed")
            case .message: try await Self.message(from: "Ada", saying: "Lunch at noon?")
            }
            try await center.add(UNNotificationRequest(identifier: kind.rawValue, content: content, trigger: nil))
            posted = kind.rawValue
        } catch {
            let error = error as NSError
            posted = "failed: \(error.domain) \(error.code)"
        }
    }

    /// Takes back what this screen posted and forgets what came of it.
    func clear() {
        UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: Kind.allCases.map(\.rawValue))
        (posted, reply, opened) = ("none", "none", "none")
    }

    private static func content(title: String, body: String) -> UNMutableNotificationContent {
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        return content
    }

    /// A communication notification: the incoming message donated, and the content updated from it,
    /// which puts the sender's avatar on it. Needs the app's
    /// `com.apple.developer.usernotifications.communication` entitlement.
    private static func message(from name: String, saying text: String) async throws -> UNNotificationContent {
        let sender = INPerson(
            personHandle: INPersonHandle(value: "playground-\(name)", type: .unknown),
            nameComponents: nil,
            displayName: name,
            image: avatar(name).map(INImage.init(imageData:)),
            contactIdentifier: nil,
            customIdentifier: "playground-\(name)"
        )
        let intent = INSendMessageIntent(
            recipients: nil,
            outgoingMessageType: .outgoingMessageText,
            content: text,
            speakableGroupName: nil,
            conversationIdentifier: "playground-\(name)",
            serviceName: nil,
            sender: sender,
            attachments: nil
        )
        let interaction = INInteraction(intent: intent, response: nil)
        interaction.direction = .incoming
        try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, any Error>) in
            interaction.donate { error in
                done.resume(with: error.map(Result.failure) ?? .success(()))
            }
        }
        let content = content(title: name, body: text)
        content.categoryIdentifier = category
        return try content.updating(from: intent)
    }

    /// The first letter of `name` on orange, as PNG.
    private static func avatar(_ name: String) -> Data? {
        let size = CGSize(width: 192, height: 192)
        return UIGraphicsImageRenderer(size: size).image { context in
            UIColor.systemOrange.setFill()
            context.fill(CGRect(origin: .zero, size: size))
            let letter = NSAttributedString(
                string: String(name.prefix(1)),
                attributes: [.font: UIFont.boldSystemFont(ofSize: 110), .foregroundColor: UIColor.white]
            )
            let box = letter.size()
            letter.draw(at: CGPoint(x: (size.width - box.width) / 2, y: (size.height - box.height) / 2))
        }.pngData()
    }

    // MARK: UNUserNotificationCenterDelegate, called on the main thread

    /// Shown while the app is in front too.
    nonisolated func userNotificationCenter(
        _: UNUserNotificationCenter,
        willPresent _: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .list])
    }

    nonisolated func userNotificationCenter(
        _: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let id = response.notification.request.identifier
        let tapped = response.actionIdentifier == UNNotificationDefaultActionIdentifier
        let text = (response as? UNTextInputNotificationResponse)?.userText
        MainActor.assumeIsolated {
            if tapped {
                opened = id
            }
            if let text {
                reply = text
            }
        }
        completionHandler()
    }
}

// MARK: - Notifications Demo

/// Posts a plain notification and a message with a sender, an avatar and a Reply action, and shows
/// the reply and the tap that came back.
struct NotificationsDemo: View {
    @State private var fixture = NotificationFixture.shared
    @Environment(\.autoMobileTheme) private var theme

    var body: some View {
        List {
            Section("Post") {
                Button("Post plain") { post(.plain) }
                    .accessibilityIdentifier("notifications_post_plain")
                Button("Post message") { post(.message) }
                    .accessibilityIdentifier("notifications_post_message")
                Button("Clear") { fixture.clear() }
                    .accessibilityIdentifier("notifications_clear")
            }

            Section("What came of it") {
                value("Posted: \(fixture.posted)", id: "notifications_posted")
                value("Reply: \(fixture.reply)", id: "notifications_reply")
                value("Opened: \(fixture.opened)", id: "notifications_opened")
            }
        }
        .scrollContentBackground(.hidden)
        .background(theme.background)
        .playgroundContent()
        .navigationTitle("Notifications")
        .navigationBarTitleDisplayMode(.inline)
        .trackNavigation(destination: "NotificationsDemo")
    }

    private func post(_ kind: NotificationFixture.Kind) {
        Task { await fixture.post(kind) }
    }

    private func value(_ text: String, id: String) -> some View {
        Text(text)
            .foregroundStyle(theme.textPrimary)
            .accessibilityIdentifier(id)
    }
}

#Preview {
    NavigationStack {
        NotificationsDemo()
    }
    .autoMobileTheme()
}
