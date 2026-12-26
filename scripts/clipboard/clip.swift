// The clipboard of a Mac, as the Finder reads it, for the test of cutting
// and pasting (mac-test.sh).
//
//   clip files          the files on it, one path per line
//   clip text           the text on it
//   clip kinds          what each thing on it is offered as
//   clip set <text>     puts a text on it, as another program that copies
import AppKit

let arguments = CommandLine.arguments
let board = NSPasteboard.general
guard arguments.count >= 2 else {
    FileHandle.standardError.write("clip: to do what?\n".data(using: .utf8)!)
    exit(2)
}
switch arguments[1] {
case "files":
    for item in board.pasteboardItems ?? [] {
        if let address = item.string(forType: .fileURL), let file = URL(string: address) {
            print(file.path)
        }
    }
case "text":
    if let text = board.string(forType: .string) {
        print(text)
    }
case "kinds":
    for (number, item) in (board.pasteboardItems ?? []).enumerated() {
        print("\(number): \(item.types.map { $0.rawValue }.joined(separator: " "))")
    }
case "set":
    guard arguments.count >= 3 else {
        FileHandle.standardError.write("clip: a text is missing\n".data(using: .utf8)!)
        exit(2)
    }
    board.clearContents()
    exit(board.setString(arguments[2], forType: .string) ? 0 : 1)
default:
    FileHandle.standardError.write("clip: unknown request \(arguments[1])\n".data(using: .utf8)!)
    exit(2)
}
