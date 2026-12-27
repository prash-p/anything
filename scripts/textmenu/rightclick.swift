// A click with the right button of the mouse on a Mac that nobody sits
// at, for the test of the menu of a text field (mac-test.sh).
//
//   rightclick X Y
//
// The place is counted from the top left of the main screen, in points.
// Takes the same permission as ../drag/hand.swift (Accessibility).
import CoreGraphics
import Foundation

let arguments = CommandLine.arguments
guard arguments.count == 3, let x = Double(arguments[1]), let y = Double(arguments[2]) else {
    FileHandle.standardError.write("rightclick: where?\n".data(using: .utf8)!)
    exit(2)
}
let source = CGEventSource(stateID: .hidSystemState)
let place = CGPoint(x: x, y: y)
func send(_ kind: CGEventType, _ button: CGMouseButton) {
    guard let event = CGEvent(mouseEventSource: source, mouseType: kind,
                              mouseCursorPosition: place, mouseButton: button) else {
        FileHandle.standardError.write("rightclick: no event could be made\n".data(using: .utf8)!)
        exit(1)
    }
    event.post(tap: .cghidEventTap)
}
send(.mouseMoved, .left)
usleep(200_000)
send(.rightMouseDown, .right)
usleep(80_000)
send(.rightMouseUp, .right)
usleep(200_000)
