use super::*;

/// Builds a [`View`]'s flat node list from nested calls.
///
/// ```ignore
/// let mut view = ViewBuilder::column();
/// view.text("Recent files", TextStyle::Heading);
/// view.list_item("open:README.md", "README.md", None);
/// lathe_extension_api::update_view("recent", &view.build())?;
/// ```
pub struct ViewBuilder {
    nodes: Vec<Node>,
    /// Index of the container new children are added to.
    current: u32,
}

impl ViewBuilder {
    fn new(root: NodeKind) -> Self {
        Self {
            nodes: vec![Node {
                kind: root,
                children: Vec::new(),
            }],
            current: 0,
        }
    }

    /// A view whose root lays children out top to bottom.
    pub fn column() -> Self {
        Self::new(NodeKind::Column)
    }

    /// A view whose root lays children out left to right.
    pub fn row() -> Self {
        Self::new(NodeKind::Row)
    }

    /// A view whose root is a column that scrolls when it overflows.
    pub fn scroll() -> Self {
        Self::new(NodeKind::Scroll)
    }

    /// Adds any node. The other methods are shorthands for this.
    pub fn push(&mut self, kind: NodeKind) -> u32 {
        let index = self.nodes.len() as u32;
        self.nodes.push(Node {
            kind,
            children: Vec::new(),
        });
        let parent = self.current as usize;
        self.nodes[parent].children.push(index);
        index
    }

    pub fn text(&mut self, text: &str, style: TextStyle) -> &mut Self {
        self.push(NodeKind::Text(TextNode {
            text: text.to_string(),
            style,
            tone: Tone::Neutral,
        }));
        self
    }

    /// Text in a theme color, e.g. an error message.
    pub fn toned_text(&mut self, text: &str, style: TextStyle, tone: Tone) -> &mut Self {
        self.push(NodeKind::Text(TextNode {
            text: text.to_string(),
            style,
            tone,
        }));
        self
    }

    pub fn button(&mut self, id: &str, label: &str, icon: Option<&str>) -> &mut Self {
        self.push(NodeKind::Button(ButtonNode {
            id: id.to_string(),
            label: label.to_string(),
            icon: icon.map(str::to_string),
            tooltip: None,
            disabled: false,
        }));
        self
    }

    pub fn list_item(&mut self, id: &str, label: &str, detail: Option<&str>) -> &mut Self {
        self.push(NodeKind::ListItem(ListItemNode {
            id: id.to_string(),
            label: label.to_string(),
            detail: detail.map(str::to_string),
            icon: None,
            tooltip: None,
            selected: false,
            disabled: false,
            indent: 0,
            disclosure: Disclosure::None,
            menu: Vec::new(),
        }));
        self
    }

    /// A list item for tree views: `indent` is its nesting level and
    /// `disclosure` whether it shows an expand arrow.
    pub fn tree_item(
        &mut self,
        id: &str,
        label: &str,
        indent: u8,
        disclosure: Disclosure,
        selected: bool,
    ) -> &mut Self {
        self.push(NodeKind::ListItem(ListItemNode {
            id: id.to_string(),
            label: label.to_string(),
            detail: None,
            icon: None,
            tooltip: None,
            selected,
            disabled: false,
            indent,
            disclosure,
            menu: Vec::new(),
        }));
        self
    }

    pub fn text_input(&mut self, id: &str, value: &str, placeholder: Option<&str>) -> &mut Self {
        self.push(NodeKind::TextInput(TextInputNode {
            id: id.to_string(),
            value: value.to_string(),
            placeholder: placeholder.map(str::to_string),
            disabled: false,
        }));
        self
    }

    pub fn checkbox(&mut self, id: &str, label: &str, checked: bool) -> &mut Self {
        self.push(NodeKind::Checkbox(CheckboxNode {
            id: id.to_string(),
            label: label.to_string(),
            checked,
            disabled: false,
        }));
        self
    }

    pub fn badge(&mut self, text: &str, tone: Tone) -> &mut Self {
        self.push(NodeKind::Badge(BadgeNode {
            text: text.to_string(),
            tone,
        }));
        self
    }

    pub fn icon(&mut self, name: &str) -> &mut Self {
        self.push(NodeKind::Icon(name.to_string()));
        self
    }

    pub fn divider(&mut self) -> &mut Self {
        self.push(NodeKind::Divider);
        self
    }

    pub fn spacer(&mut self) -> &mut Self {
        self.push(NodeKind::Spacer);
        self
    }

    /// Gives the most recently added list item a right-click menu of
    /// `(id, label)` entries. Does nothing if the last node isn't a list item.
    pub fn menu(&mut self, entries: &[(&str, &str)]) -> &mut Self {
        if let Some(Node {
            kind: NodeKind::ListItem(item),
            ..
        }) = self.nodes.last_mut()
        {
            item.menu = entries
                .iter()
                .map(|(id, label)| MenuEntry {
                    id: id.to_string(),
                    label: label.to_string(),
                })
                .collect();
        }
        self
    }

    /// A dropdown of `(value, label)` options.
    pub fn select(
        &mut self,
        id: &str,
        options: &[(&str, &str)],
        selected: Option<&str>,
    ) -> &mut Self {
        self.push(NodeKind::Select(SelectNode {
            id: id.to_string(),
            options: options
                .iter()
                .map(|(value, label)| SelectOption {
                    value: value.to_string(),
                    label: label.to_string(),
                })
                .collect(),
            selected: selected.map(str::to_string),
            placeholder: None,
            disabled: false,
        }));
        self
    }

    /// A list of `row_count` rows that Lathe asks for as they scroll into view
    /// (see [`on_provide_rows`]). Change `revision` to make it ask again.
    pub fn virtual_list(&mut self, id: &str, row_count: u32, revision: u32) -> &mut Self {
        self.push(NodeKind::VirtualList(VirtualListNode {
            id: id.to_string(),
            row_count,
            revision,
        }));
        self
    }

    /// A progress bar from 0.0 to 1.0, or a spinner when `fraction` is `None`.
    pub fn progress(&mut self, fraction: Option<f32>, label: Option<&str>) -> &mut Self {
        self.push(NodeKind::Progress(ProgressNode {
            fraction,
            label: label.map(str::to_string),
        }));
        self
    }

    pub fn markdown(&mut self, markdown: &str) -> &mut Self {
        self.push(NodeKind::Markdown(markdown.to_string()));
        self
    }

    /// An image from a file's bytes, such as SVG a tool wrote. `alt` is
    /// shown instead when the image can't be drawn.
    pub fn image(&mut self, data: Vec<u8>, format: ImageFormat, alt: Option<&str>) -> &mut Self {
        self.push(NodeKind::Image(ImageNode {
            data,
            format,
            alt: alt.map(str::to_string),
        }));
        self
    }

    /// Adds a nested row or column and fills it with `contents`.
    pub fn nested(&mut self, row: bool, contents: impl FnOnce(&mut Self)) -> &mut Self {
        self.container(if row { NodeKind::Row } else { NodeKind::Column }, contents)
    }

    /// Adds a nested scrolling column and fills it with `contents`.
    pub fn scrolling(&mut self, contents: impl FnOnce(&mut Self)) -> &mut Self {
        self.container(NodeKind::Scroll, contents)
    }

    fn container(&mut self, kind: NodeKind, contents: impl FnOnce(&mut Self)) -> &mut Self {
        let index = self.push(kind);
        let parent = std::mem::replace(&mut self.current, index);
        contents(self);
        self.current = parent;
        self
    }

    pub fn build(self) -> View {
        View { nodes: self.nodes }
    }
}
