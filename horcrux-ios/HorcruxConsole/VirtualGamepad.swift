import GameController
import HorcruxConsoleKit
import SwiftUI

/// The on-screen gamepad (W3C standard layout: A B X Y, shoulders, triggers, D-pad, Back/Guide/Start, two sticks; a
/// quick tap on a stick presses it). Each control takes its own finger, so sticks and buttons work together.
struct VirtualGamepad: View {
    let input: ConsoleInput
    @State private var state = PadState(index: freePadIndex(used: Set(GCPads.usedIndices())))

    var body: some View {
        GeometryReader { geo in
            let u = min(geo.size.width, geo.size.height) / 100
            ZStack {
                padButton("LT", 6, x: 8 * u, y: 6 * u, w: 16 * u, h: 7 * u)
                padButton("LB", 4, x: 8 * u, y: 15 * u, w: 16 * u, h: 7 * u)
                padButton("RT", 7, x: geo.size.width - 24 * u, y: 6 * u, w: 16 * u, h: 7 * u)
                padButton("RB", 5, x: geo.size.width - 24 * u, y: 15 * u, w: 16 * u, h: 7 * u)
                // D-pad
                padButton("\u{25b2}", 12, x: 19 * u, y: 30 * u, w: 10 * u, h: 10 * u)
                padButton("\u{25bc}", 13, x: 19 * u, y: 50 * u, w: 10 * u, h: 10 * u)
                padButton("\u{25c0}", 14, x: 9 * u, y: 40 * u, w: 10 * u, h: 10 * u)
                padButton("\u{25b6}", 15, x: 29 * u, y: 40 * u, w: 10 * u, h: 10 * u)
                // face buttons
                let fx = geo.size.width - 30 * u
                padButton("Y", 3, x: fx, y: 28 * u, w: 11 * u, h: 11 * u, round: true)
                padButton("A", 0, x: fx, y: 50 * u, w: 11 * u, h: 11 * u, round: true)
                padButton("X", 2, x: fx - 11 * u, y: 39 * u, w: 11 * u, h: 11 * u, round: true)
                padButton("B", 1, x: fx + 11 * u, y: 39 * u, w: 11 * u, h: 11 * u, round: true)
                padButton("Back", 8, x: geo.size.width / 2 - 22 * u, y: geo.size.height - 12 * u, w: 12 * u, h: 6 * u)
                padButton("Guide", 16, x: geo.size.width / 2 - 6 * u, y: geo.size.height - 12 * u, w: 12 * u, h: 6 * u)
                padButton("Start", 9, x: geo.size.width / 2 + 10 * u, y: geo.size.height - 12 * u, w: 12 * u, h: 6 * u)
                Stick(axis: 0, click: 10, radius: 13 * u, state: $state, send: send)
                    .position(x: 18 * u, y: geo.size.height - 18 * u)
                Stick(axis: 2, click: 11, radius: 13 * u, state: $state, send: send)
                    .position(x: geo.size.width - 18 * u, y: geo.size.height - 18 * u)
            }
        }
        // a container: without it the identifier replaces every control's own (vp-b0...)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("virtual-gamepad")
    }

    private func send() { input.pad(state) }

    private func padButton(_ label: String, _ i: Int, x: CGFloat, y: CGFloat, w: CGFloat, h: CGFloat, round: Bool = false) -> some View {
        let on = state.pressed[i]
        return Text(label)
            .font(.system(size: max(10, h * 0.4), weight: .semibold))
            .foregroundStyle(.white)
            .frame(width: w, height: h)
            .background(RoundedRectangle(cornerRadius: round ? w / 2 : 8).fill(.white.opacity(on ? 0.45 : 0.18)))
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0)
                .onChanged { _ in if !state.pressed[i] { state.set(button: i, pressed: true); send() } }
                .onEnded { _ in state.set(button: i, pressed: false); send() })
            .position(x: x + w / 2, y: y + h / 2)
            .accessibilityIdentifier("vp-b\(i)")
    }
}

private struct Stick: View {
    let axis: Int, click: Int
    let radius: CGFloat
    @Binding var state: PadState
    let send: () -> Void
    @State private var knob = CGSize.zero
    @State private var t0 = Date()
    @State private var moved = false

    var body: some View {
        Circle().fill(.white.opacity(0.12))
            .overlay(Circle().fill(.white.opacity(0.35)).frame(width: radius, height: radius).offset(knob))
            .frame(width: radius * 2, height: radius * 2)
            .contentShape(Circle())
            .gesture(DragGesture(minimumDistance: 0)
                .onChanged { g in
                    if knob == .zero && !moved { t0 = Date() }
                    let s = PadState.stick(dx: g.translation.width, dy: g.translation.height, radius: Double(radius))
                    if s.magnitude > 0.2 { moved = true }
                    state.axes[axis] = s.x
                    state.axes[axis + 1] = s.y
                    knob = CGSize(width: s.x * radius * 0.6, height: s.y * radius * 0.6)
                    send()
                }
                .onEnded { _ in
                    state.axes[axis] = 0
                    state.axes[axis + 1] = 0
                    knob = .zero
                    send()
                    if !moved, Date().timeIntervalSince(t0) < 0.25 {
                        state.set(button: click, pressed: true)
                        send()
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.06) { state.set(button: click, pressed: false); send() }
                    }
                    moved = false
                })
            .accessibilityIdentifier(axis == 0 ? "vp-ls" : "vp-rs")
    }
}

enum GCPads {
    static func usedIndices() -> [Int] {
        GCController.controllers().filter { $0.extendedGamepad != nil }.indices.map { $0 & 3 }
    }
}
