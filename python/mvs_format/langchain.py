"""A LangChain vector store over an MVS namespace.

    from mvs.langchain import MVSVectorStore

    store = MVSVectorStore("./plane", embedding=OpenAIEmbeddings(), namespace="ns_docs")
    store.add_texts(["the dog sleeps"], metadatas=[{"topic": "pets"}])
    store.similarity_search("where is the dog", k=4, filter={"topic": "pets"})
    store.as_retriever()

    # a namespace Mixpeek wrote, read straight from the bucket (read only), with the embedding model it used:
    MVSVectorStore("gs://bucket/mvs", embedding=e5, namespace="ns_x", vector="text_extractor_v1_embedding",
                   collection="col_abc", text_key="text")

A document is one MVS point. Its id is the payload's `document_id` (the point id when there is none); its text is
the payload field `text_key`; its metadata is the payload's other fields, with the `metadata` object's keys merged in
at the top, as LangChain expects. `document_id`, `collection_id` and `_internal` are left out of the metadata, so a
document added through this store comes back with exactly the metadata it was given. `add_*` and `delete` append a commit, which only a local plane takes; a namespace in object storage is read
only here. Search is exact over the namespace at its newest commit; the vectors are read once per commit.
"""

from __future__ import annotations

from typing import Any, Callable, Iterable, Sequence

try:
    from langchain_core.documents import Document
    from langchain_core.embeddings import Embeddings
    from langchain_core.vectorstores import VectorStore
except ImportError:  # pragma: no cover
    raise ImportError("this needs langchain-core: pip install 'mvs-format[langchain]'") from None

import numpy as np

from .namespace import open as open_plane
from .search import points, top_k
from .wal import MvsError


IDENTITY = ("document_id", "collection_id", "_internal")


class MVSVectorStore(VectorStore):
    def __init__(self, root, embedding: Embeddings, namespace: str = "ns_langchain", vector: str = "embedding",
                 collection: str | None = None, text_key: str = "text", metric: str = "cosine"):
        self.root, self.namespace, self.vector = root, namespace, vector
        self.collection, self.text_key, self.metric = collection, text_key, metric
        self._embedding = embedding
        self._cache = None

    @property
    def embeddings(self) -> Embeddings:
        return self._embedding

    # reading

    def _ns(self):
        try:
            return open_plane(self.root).namespace(self.namespace)
        except MvsError as e:
            if e.code == "NotFound":
                return None
            raise

    def _doc(self, pid: str, payload: dict) -> Document:
        meta = {k: v for k, v in payload.items() if k not in IDENTITY + (self.text_key, "metadata")}
        if isinstance(payload.get("metadata"), dict):
            meta.update(payload["metadata"])
        return Document(id=payload.get("document_id") or pid, page_content=payload.get(self.text_key) or "", metadata=meta)

    def _points(self) -> dict[str, tuple[str, dict]]:
        """document id -> (point id, payload) for the documents this store can see."""
        ns = self._ns()
        if ns is None:
            return {}
        where = self._where(None)
        return {p["payload"].get("document_id") or pid: (pid, p["payload"])
                for pid, p in ns.documents().items() if where(p["payload"])}

    def _where(self, filter) -> Callable[[dict], bool]:
        def ok(p: dict) -> bool:
            if self.collection and p.get("collection_id") != self.collection:
                return False
            if filter is None:
                return True
            if callable(filter):
                return bool(filter(p))
            meta = {**{k: v for k, v in p.items() if k != "metadata"}, **(p.get("metadata") or {})}
            return all(meta.get(k) == v for k, v in filter.items())
        return ok

    def _index(self):
        """(ids, payloads, matrix) of the vectors at the newest commit, read once per commit: a query costs a head
        check and a matrix product, not a read of the namespace."""
        ns = self._ns()
        if ns is None:
            return [], [], None
        head = ns.head()
        if self._cache is None or self._cache[0] != head:
            self._cache = (head, *points(ns, self.vector, at=head))
        return self._cache[1:]

    def similarity_search_by_vector_with_score(self, embedding: list[float], k: int = 4, filter=None,
                                               **kwargs: Any) -> list[tuple[Document, float]]:
        ids, pays, m = self._index()
        if not ids:
            return []
        where = self._where(filter)
        mask = np.array([where(p) for p in pays], bool)
        hits = top_k(ids, pays, m, embedding, k, self.metric, self.vector, mask)
        return [(self._doc(pid, payload), score) for pid, score, payload in hits]

    def similarity_search_by_vector(self, embedding: list[float], k: int = 4, filter=None, **kwargs: Any) -> list[Document]:
        return [d for d, _ in self.similarity_search_by_vector_with_score(embedding, k, filter)]

    def similarity_search_with_score(self, query: str, k: int = 4, filter=None, **kwargs: Any) -> list[tuple[Document, float]]:
        return self.similarity_search_by_vector_with_score(self._embedding.embed_query(query), k, filter)

    def similarity_search(self, query: str, k: int = 4, filter=None, **kwargs: Any) -> list[Document]:
        return [d for d, _ in self.similarity_search_with_score(query, k, filter)]

    def _select_relevance_score_fn(self) -> Callable[[float], float]:
        if self.metric == "cosine":
            return lambda s: (s + 1.0) / 2.0
        if self.metric == "l2":
            return lambda s: 1.0 / (1.0 - s)  # scores are negative distances
        return lambda s: s

    def get_by_ids(self, ids: Sequence[str], /) -> list[Document]:
        pts = self._points()
        return [self._doc(*pts[i]) for i in ids if i in pts]

    # writing

    def _writer(self):
        root = str(self.root)
        if "://" in root and not root.startswith("file://"):
            raise MvsError("ReadOnly", f"{root} is object storage; this store writes only to a local plane")
        return open_plane(self.root).writer(self.namespace)

    def add_texts(self, texts: Iterable[str], metadatas: list[dict] | None = None, *, ids: list[str] | None = None,
                  **kwargs: Any) -> list[str]:
        import uuid

        texts = list(texts)
        if not texts:
            return []
        ids = [i or uuid.uuid4().hex for i in (ids or [None] * len(texts))]
        vecs = self._embedding.embed_documents(texts)
        w = self._writer()
        for i, text, v, md in zip(ids, texts, vecs, metadatas or [{}] * len(texts)):
            payload = {"document_id": i, "collection_id": self.collection or "langchain", self.text_key: text}
            if md:
                payload["metadata"] = md
            w.upsert(i, payload, {self.vector: list(v)})
        w.commit()
        return ids

    def add_documents(self, documents: list[Document], **kwargs: Any) -> list[str]:
        ids = kwargs.pop("ids", None) or [d.id for d in documents]
        return self.add_texts([d.page_content for d in documents], [d.metadata for d in documents], ids=ids, **kwargs)

    def delete(self, ids: list[str] | None = None, **kwargs: Any) -> bool | None:
        if not ids:
            return None
        pts = self._points()
        gone = [pts[i][0] for i in ids if i in pts]
        if gone:
            w = self._writer()
            for pid in gone:
                w.delete(pid)
            w.commit()
        return True

    @classmethod
    def from_texts(cls, texts: list[str], embedding: Embeddings, metadatas: list[dict] | None = None, *,
                   ids: list[str] | None = None, root=None, **kwargs: Any) -> "MVSVectorStore":
        if root is None:
            raise ValueError("name the plane: MVSVectorStore.from_texts(texts, embedding, root='./plane')")
        store = cls(root, embedding, **kwargs)
        store.add_texts(texts, metadatas, ids=ids)
        return store
