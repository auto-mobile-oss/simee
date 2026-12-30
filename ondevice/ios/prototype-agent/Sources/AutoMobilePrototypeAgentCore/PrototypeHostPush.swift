import Foundation

/// A push simee sent through the system because no connection reaches the app (#4093). Its payload names the
/// prototype and the notification beside `aps`, and carries the push's own data as JSON text.
enum PrototypeHostPush {
    static let dataKey = "prototypePushData"

    /// What a tap on it hands to `notifications.opened`; nil for a notification that is no such push.
    static func data(in userInfo: [AnyHashable: Any]) -> JSONValue? {
        guard let text = userInfo[dataKey] as? String else { return nil }
        return (try? JSONDecoder().decode(JSONValue.self, from: Data(text.utf8))) ?? .object([:])
    }
}
