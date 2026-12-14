import SwiftUI

// Name the property wrapper explicitly on SDKs that also expose a separate State macro.
typealias RelayState<Value> = State<Value>

enum RelaySpace {
    static let tiny: CGFloat = 4
    static let small: CGFloat = 8
    static let medium: CGFloat = 12
    static let related: CGFloat = 16
    static let section: CGFloat = 24
    static let page: CGFloat = 36
}

enum RelayRadius {
    static let control: CGFloat = 8
    static let row: CGFloat = 10
    static let symbol: CGFloat = 16
}

struct RelayPalette {
    let dark: Bool

    init(_ scheme: ColorScheme) { dark = scheme == .dark }

    var canvas: Color { dark ? rgb(24, 26, 31) : rgb(249, 250, 252) }
    var surface: Color { dark ? rgb(32, 35, 42) : rgb(255, 255, 255) }
    var divider: Color { Color.primary.opacity(dark ? 0.12 : 0.09) }
    var hover: Color { Color.primary.opacity(dark ? 0.055 : 0.035) }
    var accent: Color { dark ? rgb(145, 168, 255) : rgb(51, 80, 198) }
    var onAccent: Color { dark ? rgb(22, 30, 62) : .white }
    var selected: Color { accent.opacity(dark ? 0.13 : 0.075) }
    var track: Color { Color.primary.opacity(dark ? 0.11 : 0.085) }
    var caution: Color { dark ? rgb(243, 177, 116) : rgb(151, 72, 25) }

    private func rgb(_ r: Double, _ g: Double, _ b: Double) -> Color {
        Color(red: r / 255, green: g / 255, blue: b / 255)
    }
}

struct RelayPrimaryButton: ButtonStyle {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        let palette = RelayPalette(scheme)
        configuration.label
            .font(.system(size: 13, weight: .semibold))
            .padding(.horizontal, 14)
            .frame(minHeight: 33)
            .foregroundStyle(enabled ? palette.onAccent : Color.secondary)
            .background(
                enabled ? palette.accent.opacity(configuration.isPressed ? 0.82 : 1) : palette.track,
                in: RoundedRectangle(cornerRadius: RelayRadius.control)
            )
            .contentShape(.rect(cornerRadius: RelayRadius.control))
    }
}
