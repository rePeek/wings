use agent_client_protocol::schema::v1 as acp;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Image(Image),
    Audio(Audio),
    Resource(Resource),
    ResourceLink(ResourceLink),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub data: String,
    pub mime_type: String,
    pub uri: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Audio {
    pub data: String,
    pub mime_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resource {
    pub resource: ResourceKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceKind {
    Text {
        text: String,
        uri: String,
        mime_type: Option<String>,
    },
    Blob {
        blob: String,
        uri: String,
        mime_type: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceLink {
    pub name: String,
    pub uri: String,
    pub description: Option<String>,
    pub mime_type: Option<String>,
    pub size: Option<i64>,
    pub title: Option<String>,
}

impl From<String> for Content {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<&str> for Content {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl Content {
    pub(crate) fn from_acp(block: acp::ContentBlock) -> Option<Self> {
        Some(match block {
            acp::ContentBlock::Text(text) => Self::Text(text.text),
            acp::ContentBlock::Image(image) => Self::Image(Image {
                data: image.data,
                mime_type: image.mime_type,
                uri: image.uri,
            }),
            acp::ContentBlock::Audio(audio) => Self::Audio(Audio {
                data: audio.data,
                mime_type: audio.mime_type,
            }),
            acp::ContentBlock::ResourceLink(link) => Self::ResourceLink(ResourceLink {
                name: link.name,
                uri: link.uri,
                description: link.description,
                mime_type: link.mime_type,
                size: link.size,
                title: link.title,
            }),
            acp::ContentBlock::Resource(resource) => Self::Resource(Resource {
                resource: match resource.resource {
                    acp::EmbeddedResourceResource::TextResourceContents(text) => {
                        ResourceKind::Text {
                            text: text.text,
                            uri: text.uri,
                            mime_type: text.mime_type,
                        }
                    }
                    acp::EmbeddedResourceResource::BlobResourceContents(blob) => {
                        ResourceKind::Blob {
                            blob: blob.blob,
                            uri: blob.uri,
                            mime_type: blob.mime_type,
                        }
                    }
                    _ => return None,
                },
            }),
            _ => return None,
        })
    }

    pub(crate) fn to_acp(&self) -> acp::ContentBlock {
        match self {
            Self::Text(text) => acp::ContentBlock::Text(acp::TextContent::new(text.clone())),
            Self::Image(image) => acp::ContentBlock::Image(
                acp::ImageContent::new(image.data.clone(), image.mime_type.clone())
                    .uri(image.uri.clone()),
            ),
            Self::Audio(audio) => acp::ContentBlock::Audio(acp::AudioContent::new(
                audio.data.clone(),
                audio.mime_type.clone(),
            )),
            Self::ResourceLink(link) => acp::ContentBlock::ResourceLink(
                acp::ResourceLink::new(link.name.clone(), link.uri.clone())
                    .description(link.description.clone())
                    .mime_type(link.mime_type.clone())
                    .size(link.size)
                    .title(link.title.clone()),
            ),
            Self::Resource(resource) => {
                acp::ContentBlock::Resource(acp::EmbeddedResource::new(match &resource.resource {
                    ResourceKind::Text {
                        text,
                        uri,
                        mime_type,
                    } => acp::EmbeddedResourceResource::TextResourceContents(
                        acp::TextResourceContents::new(text.clone(), uri.clone())
                            .mime_type(mime_type.clone()),
                    ),
                    ResourceKind::Blob {
                        blob,
                        uri,
                        mime_type,
                    } => acp::EmbeddedResourceResource::BlobResourceContents(
                        acp::BlobResourceContents::new(blob.clone(), uri.clone())
                            .mime_type(mime_type.clone()),
                    ),
                }))
            }
        }
    }
}
