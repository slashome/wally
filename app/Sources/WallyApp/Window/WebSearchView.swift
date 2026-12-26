import AppKit
import SwiftUI
import WallyCore

struct WebSearchView: View {
    @Environment(AppModel.self) private var model
    @State private var query = ""
    @State private var searched = ""
    @State private var minimum: MinimumSize = .fullHD
    @State private var results: [WebImage] = []
    @State private var details: [WebImage.ID: RemoteImageDetails] = [:]
    @State private var page = 1
    @State private var isLoading = false
    @State private var exhausted = false
    @State private var failure: String?
    @State private var selection: WebImage.ID?
    @State private var naming: WebImage?
    @State private var proposedName: String?
    @State private var notice: String?

    private let columns = [GridItem(.adaptive(minimum: 190, maximum: 260), spacing: 14)]

    var body: some View {
        content
            .navigationTitle(LocalizedKey.web.text)
            .navigationSubtitle(searched.isEmpty ? "" : LocalizedKey.imageCount.format(results.count))
            .searchable(text: $query, placement: .toolbar, prompt: LocalizedKey.searchTheWeb.text)
            .onSubmit(of: .search) { Task { await search() } }
            .toolbar {
                ToolbarItem {
                    Picker(LocalizedKey.atLeast.format(minimum.label), selection: $minimum) {
                        ForEach(MinimumSize.allCases) { size in
                            Text(LocalizedKey.atLeast.format(size.label)).tag(size)
                        }
                    }
                    .pickerStyle(.menu)
                    .fixedSize()
                }
            }
            .onChange(of: minimum) {
                guard !searched.isEmpty else { return }
                Task { await search() }
            }
            .inspector(isPresented: .constant(true)) {
                WebInspector(
                    image: selected,
                    details: selected.flatMap { details[$0.id] },
                    onAdd: { image, screen in Task { await add(image, name: nil, then: screen) } },
                    onAddAs: askName
                )
                .inspectorColumnWidth(min: 280, ideal: 380, max: 560)
            }
            .sheet(item: $naming) { image in
                NameSheet(suggested: proposedName ?? image.name) { name in
                    naming = nil
                    Task { await add(image, name: name == image.name ? nil : name, then: nil) }
                } onCancel: {
                    naming = nil
                }
            }
            .overlay(alignment: .bottom) { noticeBanner }
    }

    private var selected: WebImage? {
        results.first { $0.id == selection }
    }

    @ViewBuilder
    private var content: some View {
        if let failure, results.isEmpty {
            ContentUnavailableView(
                LocalizedKey.noResultsTitle.text,
                systemImage: "exclamationmark.triangle",
                description: Text(failure)
            )
        } else if searched.isEmpty {
            ContentUnavailableView(
                LocalizedKey.webEmptyTitle.text,
                systemImage: "globe",
                description: Text(LocalizedKey.webEmptyMessage.text)
            )
        } else if results.isEmpty && !isLoading {
            ContentUnavailableView(
                LocalizedKey.noResultsTitle.text,
                systemImage: "magnifyingglass",
                description: Text(LocalizedKey.webNoResultsMessage.format(searched))
            )
        } else {
            ScrollView {
                LazyVGrid(columns: columns, spacing: 16) {
                    ForEach(results) { image in
                        WebCell(
                            image: image,
                            details: details[image.id],
                            isSelected: image.id == selection,
                            onDetails: { details[image.id] = $0 },
                            onAdd: { screen in Task { await add(image, name: nil, then: screen) } },
                            onAddAs: { askName(for: image) }
                        )
                        .onTapGesture { selection = image.id }
                        .onAppear {
                            if image.id == results.last?.id {
                                Task { await loadMore() }
                            }
                        }
                    }
                }
                .padding(18)
                if isLoading {
                    ProgressView().padding(.bottom, 24)
                }
            }
            .overlay(alignment: .top) {
                if isLoading && results.isEmpty {
                    ProgressView().padding(.top, 40)
                }
            }
        }
    }

    @ViewBuilder
    private var noticeBanner: some View {
        if let notice {
            Text(notice)
                .font(.callout)
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(.regularMaterial, in: Capsule())
                .padding(.bottom, 16)
                .transition(.move(edge: .bottom).combined(with: .opacity))
                .task(id: notice) {
                    try? await Task.sleep(for: .seconds(4))
                    withAnimation { self.notice = nil }
                }
        }
    }

    private func search() async {
        let words = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !words.isEmpty else { return }
        searched = words
        results = []
        details = [:]
        selection = nil
        exhausted = false
        failure = nil
        await load(page: 1)
    }

    private func loadMore() async {
        guard !isLoading, !exhausted, !searched.isEmpty else { return }
        await load(page: page + 1)
    }

    private func load(page wanted: Int) async {
        let (words, size) = (searched, minimum)
        isLoading = true
        defer { isLoading = false }
        do {
            let found = try await model.findOnWeb(words, minimum: size, page: wanted)
            guard words == searched, size == minimum else { return }
            let known = Set(results.map(\.id))
            results += found.filter { !known.contains($0.id) }
            page = wanted
            exhausted = found.isEmpty
            if selection == nil { selection = results.first?.id }
        } catch {
            guard words == searched else { return }
            exhausted = true
            failure = Self.explain(error)
        }
    }

    private func askName(for image: WebImage) {
        Task {
            proposedName = await model.suggestName(for: searched)
            naming = image
        }
    }

    private func add(_ image: WebImage, name: String?, then screen: Screen?) async {
        do {
            let added = try await model.addFromWeb(url: image.image, name: name)
            withAnimation { notice = LocalizedKey.addedAs.format(added.name) }
            if let screen {
                await model.perform(.set(screen: screen.id, image: added.path))
            }
        } catch {
            withAnimation { notice = LocalizedKey.addFailed.format(Self.explain(error)) }
        }
    }

    private static func explain(_ error: Error) -> String {
        if case DaemonError.rejected(let message) = error, message.hasPrefix("unknown command") {
            return LocalizedKey.webNeedsRestart.text
        }
        return LocalizedKey.webSearchFailed.format(error.localizedDescription)
    }
}

private struct WebCell: View {
    @Environment(AppModel.self) private var model
    let image: WebImage
    let details: RemoteImageDetails?
    let isSelected: Bool
    let onDetails: (RemoteImageDetails) -> Void
    let onAdd: (Screen?) -> Void
    let onAddAs: () -> Void
    @State private var isHovered = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            RemoteImage(url: image.thumbnail)
                .aspectRatio(16 / 10, contentMode: .fit)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(isSelected ? AnyShapeStyle(.tint) : AnyShapeStyle(.separator), lineWidth: isSelected ? 3 : 0.5)
                )
                .overlay(alignment: .bottom) {
                    if isHovered { hoverActions.transition(.opacity) }
                }
                .shadow(color: .black.opacity(isHovered ? 0.18 : 0.06), radius: isHovered ? 8 : 3, y: 2)
            HStack(spacing: 6) {
                Text(image.site)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 4)
                Text(details.map(DetailsLabel.short) ?? "…")
                    .monospacedDigit()
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            Text(image.title)
                .font(.callout)
                .lineLimit(1)
                .foregroundStyle(isHovered || isSelected ? .primary : .secondary)
                .help(image.title)
        }
        .contentShape(Rectangle())
        .onHover { hovering in
            withAnimation(.easeOut(duration: 0.15)) { isHovered = hovering }
        }
        .onTapGesture(count: 2) { onAdd(nil) }
        .contextMenu { WebActions(image: image, onAdd: onAdd, onAddAs: onAddAs) }
        .task(id: image.id) {
            guard details == nil, let url = URL(string: image.image) else { return }
            if let found = try? await RemoteImageProbe.details(of: url) {
                onDetails(found)
            }
        }
    }

    private var hoverActions: some View {
        HStack(spacing: 2) {
            IconButton(systemImage: "plus", help: LocalizedKey.addToLibrary.text) { onAdd(nil) }
            IconButton(systemImage: "character.cursor.ibeam", help: LocalizedKey.addAs.text, action: onAddAs)
            if let screens = model.status?.screens, !screens.isEmpty {
                Menu {
                    ForEach(screens) { screen in
                        Button(LocalizedKey.addAndSetOn.format(ScreenTitle.of(screen, among: screens))) { onAdd(screen) }
                    }
                } label: {
                    Image(systemName: "display")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .frame(width: 26, height: 26)
                .help(LocalizedKey.addAndSetOn.format("…"))
            }
            IconButton(systemImage: "arrow.up.forward.square", help: LocalizedKey.openImage.text) {
                WebLink.open(image.image)
            }
        }
        .padding(3)
        .background(.regularMaterial, in: Capsule())
        .padding(8)
    }
}

private struct WebActions: View {
    @Environment(AppModel.self) private var model
    let image: WebImage
    let onAdd: (Screen?) -> Void
    let onAddAs: () -> Void

    var body: some View {
        Button(LocalizedKey.addToLibrary.text) { onAdd(nil) }
        Button(LocalizedKey.addAs.text, action: onAddAs)
        if let screens = model.status?.screens, !screens.isEmpty {
            Divider()
            ForEach(screens) { screen in
                Button(LocalizedKey.addAndSetOn.format(ScreenTitle.of(screen, among: screens))) { onAdd(screen) }
            }
        }
        Divider()
        Button(LocalizedKey.openImage.text) { WebLink.open(image.image) }
        Button(LocalizedKey.openPage.text) { WebLink.open(image.page) }
    }
}

private struct WebInspector: View {
    @Environment(AppModel.self) private var model
    let image: WebImage?
    let details: RemoteImageDetails?
    let onAdd: (WebImage, Screen?) -> Void
    let onAddAs: (WebImage) -> Void

    var body: some View {
        if let image {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    RemoteImage(url: image.image, fallback: image.preview, contentMode: .fit)
                        .frame(maxWidth: .infinity, minHeight: 180)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    VStack(alignment: .leading, spacing: 4) {
                        Text(image.title)
                            .font(.headline)
                            .textSelection(.enabled)
                        HStack(spacing: 8) {
                            Text(image.site)
                            if let details {
                                Text(DetailsLabel.short(details)).monospacedDigit()
                            }
                        }
                        .font(.callout)
                        .foregroundStyle(.secondary)
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        Button {
                            onAdd(image, nil)
                        } label: {
                            Label(LocalizedKey.addToLibrary.text, systemImage: "plus")
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.borderedProminent)
                        .keyboardShortcut(.defaultAction)
                        Button {
                            onAddAs(image)
                        } label: {
                            Label(LocalizedKey.addAs.text, systemImage: "character.cursor.ibeam")
                                .frame(maxWidth: .infinity)
                        }
                        if let screens = model.status?.screens, !screens.isEmpty {
                            ForEach(screens) { screen in
                                Button {
                                    onAdd(image, screen)
                                } label: {
                                    Label(LocalizedKey.addAndSetOn.format(ScreenTitle.of(screen, among: screens)), systemImage: "display")
                                        .frame(maxWidth: .infinity)
                                }
                            }
                        }
                        HStack {
                            Button(LocalizedKey.openImage.text) { WebLink.open(image.image) }
                            Button(LocalizedKey.openPage.text) { WebLink.open(image.page) }
                        }
                        .buttonStyle(.link)
                    }
                    .controlSize(.large)
                }
                .padding(16)
            }
        } else {
            ContentUnavailableView(
                LocalizedKey.web.text,
                systemImage: "photo",
                description: Text(LocalizedKey.selectAnImage.text)
            )
        }
    }
}

private struct NameSheet: View {
    let suggested: String
    let onSave: (String) -> Void
    let onCancel: () -> Void
    @State private var name = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(LocalizedKey.imageName.text)
                .font(.headline)
            TextField(LocalizedKey.imageName.text, text: $name)
                .textFieldStyle(.roundedBorder)
                .frame(minWidth: 380)
                .onSubmit(save)
            Text(LocalizedKey.imageNameHelp.text)
                .font(.caption)
                .foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button(LocalizedKey.cancel.text, role: .cancel, action: onCancel)
                    .keyboardShortcut(.cancelAction)
                Button(LocalizedKey.add.text, action: save)
                    .keyboardShortcut(.defaultAction)
                    .disabled(name.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .padding(20)
        .onAppear { name = suggested }
    }

    private func save() {
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return }
        onSave(trimmed)
    }
}

private struct RemoteImage: View {
    let url: String
    var fallback: String?
    var contentMode: ContentMode = .fill

    var body: some View {
        AsyncImage(url: URL(string: url), transaction: Transaction(animation: .easeOut(duration: 0.15))) { phase in
            switch phase {
            case .success(let image):
                image.resizable().aspectRatio(contentMode: contentMode)
            case .failure:
                if let fallback {
                    RemoteImage(url: fallback, contentMode: contentMode)
                } else {
                    placeholder(systemImage: "photo.badge.exclamationmark")
                }
            case .empty:
                if let fallback {
                    RemoteImage(url: fallback, contentMode: contentMode)
                        .overlay(alignment: .topTrailing) {
                            ProgressView().controlSize(.small).padding(8)
                        }
                } else {
                    placeholder(systemImage: "photo")
                }
            @unknown default:
                placeholder(systemImage: "photo")
            }
        }
    }

    private func placeholder(systemImage: String) -> some View {
        Rectangle()
            .fill(.quaternary)
            .overlay {
                Image(systemName: systemImage).foregroundStyle(.tertiary)
            }
    }
}

private enum DetailsLabel {
    static func short(_ details: RemoteImageDetails) -> String {
        [details.sizeLabel, details.weightLabel].compactMap { $0 }.joined(separator: " · ")
    }
}

enum ScreenTitle {
    static func of(_ screen: Screen, among screens: [Screen]) -> String {
        screens.count > 1 ? "\(screen.index) · \(screen.name)" : screen.name
    }
}

private enum WebLink {
    static func open(_ address: String) {
        guard let url = URL(string: address) else { return }
        NSWorkspace.shared.open(url)
    }
}
