import SwiftUI
import UIKit

/// A long list over a text field, whose motion `recording_motion` compares (simee#6418).
/// `automobile://playground/demos/motion?mode=good` opens it.
struct MotionDemo: UIViewControllerRepresentable {
    enum Mode: String {
        case good
        /// The list goes where the finger took it, a moment later.
        case lag
        /// The page is at its new place at once as the keyboard comes, instead of moving with it.
        case jump
    }

    let mode: Mode

    func makeUIViewController(context _: Context) -> MotionViewController {
        MotionViewController(mode: mode)
    }

    func updateUIViewController(_: MotionViewController, context _: Context) {}
}

final class MotionViewController: UIViewController, UIScrollViewDelegate {
    private static let late: TimeInterval = 0.18
    private static let rowHeight: CGFloat = 52
    private static let words = ["amber", "birch", "cobalt", "delta", "ember", "fjord", "grove", "harbor", "iris", "juniper", "kelp"]

    private let mode: MotionDemo.Mode
    private let scroll = UIScrollView()
    private let rows = UIStackView()
    private let field = UITextField()
    private var bottom: NSLayoutConstraint?

    init(mode: MotionDemo.Mode) {
        self.mode = mode
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder _: NSCoder) {
        nil
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        let page = UIView()
        page.clipsToBounds = true
        rows.axis = .vertical
        for row in 1...80 {
            let label = UILabel()
            // Uneven lines: rows that look alike can't be told apart.
            let text = (0..<(2 + row * 7 % 4)).map { Self.words[(row * (3 + $0) + $0 * $0) % Self.words.count] }
            label.text = "\(row)  " + text.joined(separator: " ")
            label.heightAnchor.constraint(equalToConstant: Self.rowHeight).isActive = true
            rows.addArrangedSubview(label)
        }
        field.placeholder = "Message"
        field.borderStyle = .roundedRect
        field.accessibilityIdentifier = "motion_field"
        scroll.delegate = self
        scroll.accessibilityIdentifier = "motion_list"
        scroll.contentInsetAdjustmentBehavior = .never

        // The list is moved by hand, where the scroll view says: that is what the modes do wrong.
        for (child, parent) in [(page, view!), (rows, page), (scroll, page), (field, view!)] {
            child.translatesAutoresizingMaskIntoConstraints = false
            parent.addSubview(child)
        }
        let length = scroll.contentLayoutGuide
        let low = mode == .jump
            ? field.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -8)
            : field.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor, constant: -8)
        bottom = low
        NSLayoutConstraint.activate([
            page.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor),
            page.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            page.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            page.bottomAnchor.constraint(equalTo: field.topAnchor, constant: -8),
            // The list hangs from the page's bottom, as a chat's does, so it goes up with the keyboard.
            rows.topAnchor.constraint(equalTo: page.bottomAnchor, constant: -640),
            rows.leadingAnchor.constraint(equalTo: page.leadingAnchor, constant: 16),
            rows.trailingAnchor.constraint(equalTo: page.trailingAnchor, constant: -16),
            scroll.topAnchor.constraint(equalTo: page.topAnchor),
            scroll.bottomAnchor.constraint(equalTo: page.bottomAnchor),
            scroll.leadingAnchor.constraint(equalTo: page.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: page.trailingAnchor),
            length.widthAnchor.constraint(equalTo: scroll.frameLayoutGuide.widthAnchor),
            length.heightAnchor.constraint(equalToConstant: Self.rowHeight * 80),
            field.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 16),
            field.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -16),
            low,
        ])
        if mode == .jump {
            NotificationCenter.default.addObserver(
                self, selector: #selector(keyboardMoves), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        }
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        let to = CGAffineTransform(translationX: 0, y: -scrollView.contentOffset.y)
        guard mode == .lag else {
            rows.transform = to
            return
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.late) { [rows] in rows.transform = to }
    }

    @objc private func keyboardMoves(_ note: Notification) {
        guard let frame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
        let covered = max(0, view.bounds.maxY - view.convert(frame, from: nil).minY - view.safeAreaInsets.bottom)
        UIView.performWithoutAnimation {
            bottom?.constant = -covered - 8
            view.layoutIfNeeded()
        }
    }
}
