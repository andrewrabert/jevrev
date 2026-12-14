import unittest
from unittest import mock

import pygit2

from jev_lint import git
from tests import base

_SRC = 'a\nb\nc\nd\ne\nf\ng\n'
_DST = 'a\nB\nc\nd\ne\nf\ng\nh\n'


class GitTestCase(base.TempDirMixin, unittest.IsolatedAsyncioTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.root = self.make_dir()
        self.repo = base.GitRepo(self.root)
        self.git = git.Git()

    async def _repository(self) -> git.GitRepository:
        return await self.git.repository(self.root)


class RepositoryTestCase(GitTestCase):
    async def test_not_a_repository(self) -> None:
        directory = self.make_dir()
        with self.assertRaisesRegex(git.GitError, 'not in a git repository'):
            await self.git.repository(directory)

    async def test_diff(self) -> None:
        submodule = self.repo.commit({'x': 'x'})
        src = self.repo.commit(
            {
                'kept.txt': _SRC,
                'gone.txt': 'gone\n',
                'image.bin': b'\0\1\2',
                'link': base.Link('kept.txt'),
                'same.txt': 'same\n',
            }
        )
        dst = self.repo.commit(
            {
                'kept.txt': _DST,
                'added.txt': 'new\n',
                'image.bin': b'\0\1\3',
                'link': base.Link('added.txt'),
                'same.txt': 'same\n',
                'latin1.txt': b'caf\xe9\n',
                'sub': base.Gitlink(submodule),
            }
        )
        repository = await self._repository()
        diff = await self.git.diff(
            repository,
            git_src_commit=src,
            git_dst_commit=dst,
            context=1,
            inter_hunk_context=0,
        )
        self.assertEqual(
            [f.path for f in diff.files], ['added.txt', 'kept.txt', 'sub']
        )
        added, kept, _ = diff.files
        self.assertEqual(added.src_text, '')
        (hunk,) = added.hunks
        self.assertEqual(hunk.render(), ('@@ -0,0 +1 @@', ['+new']))
        self.assertEqual(kept.src_text, _SRC)
        first, second = kept.hunks
        self.assertEqual(first.render()[1], [' a', '-b', '+B', ' c'])
        self.assertEqual(second.render()[1], [' g', '+h'])
        self.assertEqual(kept.kept_lines[1], 1)
        self.assertNotIn(2, kept.kept_lines)
        self.assertEqual(len(kept.kept_lines), 6)
        self.assertEqual(
            kept.kept_lines.dst_lines(frozenset({1, 2, 3})), frozenset({1, 3})
        )

    async def test_a_removed_file_keeps_its_lines(self) -> None:
        src = self.repo.commit({'a.txt': 'a\nb\n'})
        dst = self.repo.commit({'a.txt': ''})
        diff = await self.git.diff(
            await self._repository(), src, dst, context=3, inter_hunk_context=0
        )
        (changed,) = diff.files
        (hunk,) = changed.hunks
        self.assertIsNone(hunk.dst_range)
        self.assertEqual(hunk.render()[1], ['-a', '-b'])

    async def test_a_changed_submodule(self) -> None:
        # The submodule's old commit is not in this repository.
        src = self.repo.commit({'sub': base.Gitlink('1' * 40)})
        dst = self.repo.commit({'sub': base.Gitlink(src)})
        gone = self.repo.commit({})
        repository = await self._repository()
        # A removed submodule, like a removed file, is in no diff file.
        for a, b, paths in ((src, dst, ['sub']), (dst, gone, [])):
            diff = await self.git.diff(
                repository, a, b, context=3, inter_hunk_context=0
            )
            self.assertEqual([f.path for f in diff.files], paths)

    async def test_commit_files(self) -> None:
        submodule = self.repo.commit({'x': 'x'})
        commit = self.repo.commit(
            {
                'a.txt': 'a',
                'd/b.txt': 'b',
                'link': base.Link('a.txt'),
                'sub': base.Gitlink(submodule),
            }
        )
        repository = await self._repository()
        files = self.git.commit_files(repository, commit)
        self.assertEqual(await files.paths(), ['a.txt', 'd/b.txt'])
        self.assertEqual(await files.read('d/b.txt'), b'b')
        with self.assertRaisesRegex(git.GitError, 'is not in'):
            await files.read('missing')
        with self.assertRaisesRegex(git.GitError, 'is not a file'):
            await files.read('d')

    async def test_commit_files_skips_a_path_that_is_not_utf8(self) -> None:
        blob = self.repo.repo.create_blob(b'x')
        # pygit2 cannot name a tree entry with bytes that are not UTF-8, so
        # write the tree object itself.
        tree = self.repo.repo.write(
            pygit2.enums.ObjectType.TREE,
            b''.join(
                b'100644 ' + name + b'\0' + blob.raw
                for name in (b'ok.txt', b'\xff.txt')
            ),
        )
        commit = self.repo.repo.create_commit(
            'HEAD', self.repo.signature, self.repo.signature, 'm', tree, []
        )
        files = self.git.commit_files(await self._repository(), str(commit))
        self.assertEqual(await files.paths(), ['ok.txt'])

    async def test_an_unknown_commit(self) -> None:
        self.repo.commit({'a': 'a'})
        repository = await self._repository()
        with self.assertRaisesRegex(git.GitError, 'is not a commit'):
            self.git.commit_files(repository, '0' * 40)


class CommitTestCase(GitTestCase):
    async def test_commit(self) -> None:
        first = self.repo.commit({'a': '1'})
        second = self.repo.commit({'a': '2'})
        repository = await self._repository()
        self.assertEqual(await self.git.commit(repository, 'HEAD'), second)
        self.assertEqual(await self.git.commit(repository, 'HEAD~1'), first)
        for revision in ('nope', 'HEAD~1..HEAD'):
            with self.assertRaisesRegex(git.GitError, 'is not a commit'):
                await self.git.commit(repository, revision)


class SubjectsTestCase(GitTestCase):
    async def test_subjects(self) -> None:
        src = self.repo.commit({'a': '1'}, message='Start')
        first = self.repo.commit({'a': '2'}, message='Add a\n\nIts body.\n')
        side = self.repo.commit(
            {'b': '1'}, parents=[src], ref=None, message='Add b'
        )
        self.repo.commit(
            {'a': '2', 'b': '1'}, parents=[first, side], message='Merge b'
        )
        dst = self.repo.commit({'a': '3', 'b': '1'}, message='Change a')
        repository = await self._repository()
        subjects = await self.git.subjects(repository, src, dst)
        self.assertEqual(subjects[-1], 'Change a')
        self.assertCountEqual(subjects, ['Add a', 'Add b', 'Change a'])
        self.assertEqual(await self.git.subjects(repository, dst, dst), [])

    async def test_a_subject_of_several_lines(self) -> None:
        src = self.repo.commit({'a': '1'}, message='Start')
        dst = self.repo.commit(
            {'a': '2'}, message='Change a\nacross lines\n\nIts body.\n'
        )
        repository = await self._repository()
        self.assertEqual(
            await self.git.subjects(repository, src, dst),
            ['Change a across lines'],
        )

    async def test_a_subject_ends_at_a_line_of_only_whitespace(self) -> None:
        src = self.repo.commit({'a': '1'}, message='Start')
        crlf = self.repo.commit(
            {'a': '2'}, message='Change a\r\n\r\nIts body.\r\n'
        )
        dst = self.repo.commit({'a': '3'}, message='Change b\n \nIts body.\n')
        repository = await self._repository()
        self.assertEqual(
            await self.git.subjects(repository, src, crlf), ['Change a']
        )
        self.assertEqual(
            await self.git.subjects(repository, crlf, dst), ['Change b']
        )


class LineTestCase(unittest.TestCase):
    def test_an_unknown_origin(self) -> None:
        line = mock.Mock(raw_content=b'x\n', origin='?')
        with self.assertRaisesRegex(git.GitError, 'unknown diff line origin'):
            git._line(line)

    def test_no_newline_note(self) -> None:
        line = mock.Mock(raw_content=b'\n', origin='>')
        self.assertIsNone(git._line(line))
